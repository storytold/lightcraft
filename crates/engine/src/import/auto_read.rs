//! The pixels an import reads for the Auto white balance of photos whose settings come from a preset.
//!
//! A preset on Auto stores the numbers of the photo it was saved from, so each new photo is given its own Auto, worked
//! out on its thumbnail source. Decoding that source is the slow part, and it runs here, in [`ImportJob::prepare`] (on
//! the import's worker, or, in the browser build, which has none, on the UI thread, one file per frame);
//! [`commit_prepared`](super::commit_prepared) only measures what was read.

use std::collections::HashMap;
use std::sync::Arc;

use super::job::PreparedItem;
use crate::media::{DecodedSource, FileLoader, SourceLevel, SourceRef};
use crate::presets::preset_brings_auto_wb;
use lightcraft_raw::dcp::DcpProfile;

/// What a new photo's file gave for its Auto white balance: the thumbnail source it decodes to, or, for settings that
/// do not convert a negative, only the Auto measured on it. Auto then depends on the pixels and the decoder's facts
/// alone ([`lightcraft_pipeline::negative::positive`] gives the source back unchanged), so the pixels are dropped as
/// soon as they are measured and a file holds a few bytes instead of the thumbnail's 3 MiB.
pub(super) struct AutoRead {
    /// The decode. When `measured`, its image is empty and its facts are the ones Auto uses.
    src: DecodedSource,
    /// The Auto `(temp, tint)` measured on the decoded pixels.
    measured: Option<(f64, f64)>,
    /// The same file read on the camera profile its import look develops with, when that is not the settings' one.
    look: Option<Box<AutoRead>>,
}

impl std::fmt::Debug for AutoRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AutoRead")
            .field("width", &self.src.image.width)
            .field("height", &self.src.image.height)
            .field("measured", &self.measured)
            .finish()
    }
}

impl AutoRead {
    #[cfg(test)]
    pub(super) fn has_pixels(&self) -> bool {
        self.measured.is_none()
    }

    /// The Auto of `src` measured now and its pixels dropped, unless `keep_pixels` (a negative conversion may come
    /// first and is measured on the pixels at the commit) or the decoder gave no facts to keep.
    fn new(src: DecodedSource, keep_pixels: bool) -> Self {
        let Some(info) = src.info.as_ref().filter(|_| !keep_pixels) else {
            return AutoRead { src, measured: None, look: None };
        };
        let measured = lightcraft_pipeline::auto::auto_wb(&src.image, info);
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
            measured: Some(measured),
            look: None,
        }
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
        match self.measured {
            // (measured on the source as it is: right only while `d` does not convert a negative)
            Some(wb) if !lightcraft_pipeline::negative::enabled(d) => crate::store_auto_wb(wb, &info, d),
            Some(_) => return false,
            None => crate::work_out_auto_wb(&self.src.image, &info, d),
        }
        true
    }
}

/// Which new photos the import reads, and how: taken from the session when the job is made.
#[derive(Clone)]
pub(super) struct AutoReader {
    /// The import's own preset names Auto: it applies to every file, whatever its sidecar says.
    own_preset: bool,
    /// The import's own preset names a `negative` object (it may convert one): every read is kept whole.
    own_negative: bool,
    /// The default presets that name a `negative` object (by id): a file they apply to keeps its read whole.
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
        let mut reader = AutoReader {
            own_preset,
            own_negative: false,
            negative_defaults: Default::default(),
            own_profile: None,
            defaults: super::ImportDefaults::default(),
            auto_defaults: Default::default(),
            default_profiles: HashMap::new(),
            profiles: s.media.camera_profiles.keys().filter_map(|id| s.media.camera_profile_named(id).map(|found| (id.clone(), found))).collect(),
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
    /// sidecar's, else its default preset's (the order of precedence: the commit applies the default preset first, then
    /// the sidecar, and the import's own preset last, so the last one that names a profile wins).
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

    /// Read the thumbnail source of every ready file in `items` that may end on a preset's Auto (several at once): one
    /// the import's own preset gives Auto, or, when its sidecar names no white balance of its own, one whose default
    /// preset names Auto or whose sidecar selects Auto alone. The default preset's look (which the Before view shows)
    /// is read also when a sidecar has the settings' white balance. A file that does not decode has no read: the
    /// commit keeps the preset's numbers for it.
    ///
    /// A Cancel stops the decoding. A file that was to be read and was not is not imported with the preset's numbers
    /// as its Auto: it is left out of `items`, like a file a Cancel stopped from being prepared, and the result is
    /// `true`: the batch is cut short. What this import wrote for the file (a Move's placed file, a Copy's photo, the
    /// backups it made) is removed, and so is the `Kept` item a Move put before the file's own.
    pub(super) fn read(&self, items: &mut Vec<PreparedItem>, cancel: &std::sync::atomic::AtomicBool) -> bool {
        use rayon::prelude::*;
        use std::sync::atomic::Ordering::Relaxed;
        let mut asked: Vec<(usize, SourceRef, bool, Option<SourceRef>)> = Vec::new();
        for (i, it) in items.iter().enumerate() {
            let PreparedItem::Ready(r) = it else { continue };
            // (the default preset that applies to this file, not any default: per-camera ones count only when they apply)
            let default_auto = self.look_may_need_read(r);
            // (a sidecar that names a white balance replaces the develop settings' one, not the look's; one that selects
            // Auto without numbers needs its own Auto even when no preset brings one)
            let sidecar_wb = r.sidecar.as_ref().is_some_and(|sc| sc.names_wb());
            let sidecar_auto = r.sidecar.as_ref().is_some_and(|sc| sc.selects_auto_alone());
            let settings = self.own_preset || (!sidecar_wb && (default_auto || sidecar_auto));
            let look = default_auto;
            if !settings && !look {
                continue;
            }
            // (every raw is read with its hot pixels removed: the import ignores a preset or sidecar that switches Remove
            // Hot Pixels off, so the Auto of such a raw is measured on pixels that differ by a single photosite from the
            // ones `develop.wb` and the commit's refresh decode with the photo's own setting. `decoded_fits` leaves the
            // setting out too)
            let from = |camera_profile| SourceRef::File {
                path: r.stored.clone(),
                max_edge: SourceLevel::Thumb.max_edge(),
                loader: self.loader.clone(),
                fallback: None,
                denoise: None,
                camera_profile,
                outliers: r.info.kind == lightcraft_catalog::MediaKind::Raw,
                lens: None,
                reduced: None,
            };
            // (the settings and the import look may develop with different camera profiles, each needing a read of its own)
            let look_profile = self.default_profile_of(r).and_then(|id| self.profiles.get(id)).cloned();
            let (first, second) = match (settings, look) {
                (true, true) => {
                    let (settings_profile, differs) =
                        (self.profile_of(r), look_profile.as_ref().map(|p| &p.0) != self.profile_of(r).as_ref().map(|p| &p.0));
                    (from(settings_profile), differs.then(|| from(look_profile)))
                }
                (true, false) => (from(self.profile_of(r)), None),
                (false, _) => (from(look_profile), None),
            };
            // (a measured Auto can't stand in for a negative conversion: the settings this file ends with may have one, from
            // the import's preset, the default preset that applies to it, or its sidecar)
            let keep_full = self.own_negative
                || self.default_for(r).is_some_and(|id| self.negative_defaults.contains(id))
                || r.sidecar.as_ref().is_some_and(|sc| sc.converts_negative());
            asked.push((i, first, keep_full, second));
        }
        // (a read is started only when no Cancel came before it; `None`: it was not). Each is measured as soon as it is
        // decoded (unless a negative may come first), so the thumbnails alive at once are those being decoded.
        let loaded: Vec<Option<Result<AutoRead, String>>> = asked
            .par_iter()
            .map(|(_, from, keep_full, look)| {
                (!cancel.load(Relaxed)).then(|| {
                    let mut read = AutoRead::new(from.load_source()?, *keep_full);
                    // (the look's read is only that: its failure leaves the look on the preset's numbers)
                    read.look = look.as_ref().and_then(|l| match l.load_source() {
                        Ok(src) => Some(Box::new(AutoRead::new(src, *keep_full))),
                        Err(e) => {
                            if let SourceRef::File { path, .. } = l {
                                log::warn!("Auto white balance on the import look of imported photo {path}: {e}");
                            }
                            None
                        }
                    });
                    Ok(read)
                })
            })
            .collect();
        let mut cut = Vec::new();
        for ((i, from, _, _), read) in asked.into_iter().zip(loaded) {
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
                    if let PreparedItem::Ready(r) = slot {
                        r.undo_disk();
                        cut.push(i);
                    }
                }
            }
        }
        if cut.is_empty() {
            return false;
        }
        // (a Move puts a `Kept` item right before the item of a file it adds where it is, or of a symbolic link it copies)
        let mut dropped = std::collections::HashSet::new();
        for i in cut {
            dropped.insert(i);
            if let (Some(PreparedItem::Kept(k)), Some(PreparedItem::Ready(r))) = (i.checked_sub(1).and_then(|j| items.get(j)), items.get(i))
                && k.path == r.path
            {
                dropped.insert(i - 1);
            }
        }
        let mut at = 0;
        items.retain(|_| {
            at += 1;
            !dropped.contains(&(at - 1))
        });
        true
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
            written: Vec::new(),
            auto_read: None,
        };
        assert_eq!(reader.default_for(&file(None)), Some("raw-default"));
        assert_eq!(reader.default_for(&file(Some("unsupported variant"))), Some("other-default"));
    }
}
