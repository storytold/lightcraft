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

/// The long edge of the image Auto white balance measures ([`lightcraft_pipeline::auto::auto_wb`] fits its input in a
/// 256 px square with a box filter, whatever it is given).
const MEASURED_EDGE: usize = 256;

/// What a new photo's file gave for its Auto white balance: its thumbnail source, reduced to the image Auto measures
/// (about 0.5 MiB instead of 3 MiB at the thumbnail's 512 px), with the facts the decoder gave.
pub(super) struct AutoRead {
    src: DecodedSource,
    /// The pixels were reduced: a negative conversion (not linear) measured on them gives another result than on the
    /// thumbnail, so settings that convert a negative don't use them.
    reduced: bool,
}

impl std::fmt::Debug for AutoRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AutoRead").field("width", &self.src.image.width).field("height", &self.src.image.height).finish()
    }
}

impl AutoRead {
    #[cfg(test)]
    pub(super) fn is_reduced(&self) -> bool {
        self.reduced
    }

    /// `src` as Auto measures it: reduced as [`lightcraft_pipeline::auto::auto_wb`] would reduce it, unless `keep_full`
    /// (a negative conversion may come first).
    fn new(src: DecodedSource, keep_full: bool) -> Self {
        if keep_full || src.image.width.max(src.image.height) <= MEASURED_EDGE {
            return AutoRead { src, reduced: false };
        }
        let image = lightcraft_raster::resample::fit(&src.image, MEASURED_EDGE, MEASURED_EDGE, lightcraft_raster::resample::Filter::Box);
        AutoRead { src: DecodedSource { image: Arc::new(image), denoised: None, ..src }, reduced: true }
    }

    /// The facts and pixels to work Auto out with for the settings `d` of photo `p`, when this read is the source they
    /// develop from (their camera profile and the photo's chosen lens are those the read was made with).
    pub(super) fn for_settings(
        &self,
        s: &crate::Session,
        p: &lightcraft_catalog::Photo,
        d: &lightcraft_develop::DevelopSettings,
    ) -> Option<(Arc<lightcraft_raster::Rgb32f>, lightcraft_pipeline::SourceInfo)> {
        let fits = s.media.decoded_fits(&self.src, p, &d.profile.id) && !(self.reduced && lightcraft_pipeline::negative::enabled(d));
        fits.then(|| (self.src.image.clone(), self.src.info_or(crate::media::source_info(p))))
    }
}

/// Which new photos the import reads, and how: taken from the session when the job is made.
#[derive(Clone)]
pub(super) struct AutoReader {
    /// Some preset this import can apply (the import's own, or a default one) names Auto.
    wanted: bool,
    /// The import's own preset names Auto: it applies to every file, whatever its sidecar says.
    own_preset: bool,
    /// The import's own preset converts a negative: every read is kept whole.
    own_negative: bool,
    /// The default presets that convert a negative (by id): a file they apply to keeps its read whole.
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
            profiles: HashMap::new(),
            loader: s.media.file_loader.clone(),
        };
        if !wanted {
            return reader;
        }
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
                reader.profiles.extend(s.media.camera_profile_named(&id).map(|found| (id.clone(), found)));
                reader.default_profiles.insert(p.id.clone(), id);
            }
        }
        reader
    }

    /// The imported camera profile the new photo `r` will most likely develop with: the import's own preset's, else its
    /// default preset's. A sidecar naming another one leaves the read unused for it.
    fn profile_of(&self, r: &super::job::ReadyFile) -> Option<(String, Arc<DcpProfile>)> {
        let id = self.own_profile.as_deref().or_else(|| {
            let preset = self.default_for(r)?;
            self.default_profiles.get(preset).map(String::as_str)
        })?;
        self.profiles.get(id).cloned()
    }

    /// Read the thumbnail source of every ready file in `items` that may end on a preset's Auto (several at once). A
    /// file whose sidecar names its own white balance does not, unless the import's preset names Auto after it, or the
    /// default preset's look (which the Before view shows) needs one. A file that does not decode has no read: the
    /// commit keeps the preset's numbers for it.
    ///
    /// A Cancel stops the decoding. A file that was to be read and was not is not imported with the preset's numbers
    /// as its Auto: it comes back as a failure (its copy, if a Move placed one, is rolled back), and the result is
    /// `true`: the batch is cut short.
    pub(super) fn read(&self, items: &mut [PreparedItem], cancel: &std::sync::atomic::AtomicBool) -> bool {
        use rayon::prelude::*;
        use std::sync::atomic::Ordering::Relaxed;
        if !self.wanted {
            return false;
        }
        let mut asked: Vec<(usize, SourceRef, bool)> = Vec::new();
        for (i, it) in items.iter().enumerate() {
            let PreparedItem::Ready(r) = it else { continue };
            // (a sidecar that names a white balance replaces the develop settings' one, not the look's)
            if !self.own_preset && r.sidecar.as_ref().is_some_and(|sc| sc.names_wb()) && !self.look_may_need_read(r) {
                continue;
            }
            let from = SourceRef::File {
                path: r.stored.clone(),
                max_edge: SourceLevel::Thumb.max_edge(),
                loader: self.loader.clone(),
                fallback: None,
                denoise: None,
                camera_profile: self.profile_of(r),
                outliers: r.info.kind == lightcraft_catalog::MediaKind::Raw,
                lens: None,
                reduced: None,
            };
            // (the reduced image can't be used for a negative conversion: the settings this file ends with may have one, from
            // the import's preset, the default preset that applies to it, or its sidecar)
            let keep_full = self.own_negative
                || self.default_for(r).is_some_and(|id| self.negative_defaults.contains(id))
                || r.sidecar.as_ref().is_some_and(|sc| sc.converts_negative());
            asked.push((i, from, keep_full));
        }
        // (a read is started only when no Cancel came before it; `None`: it was not). Each is reduced as soon as it is
        // decoded, so only the reduced copies are collected: the full thumbnails alive at once are those being decoded.
        let loaded: Vec<Option<Result<AutoRead, String>>> = asked
            .par_iter()
            .map(|(_, from, keep_full)| (!cancel.load(Relaxed)).then(|| from.load_source().map(|src| AutoRead::new(src, *keep_full))))
            .collect();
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
                    if let PreparedItem::Ready(r) = std::mem::replace(slot, PreparedItem::Failed(String::new(), String::new())) {
                        if let Some(pl) = &r.placed {
                            crate::import_move::rollback(pl);
                        }
                        *slot = PreparedItem::Failed(r.path, "cancelled before its Auto white balance was read".into());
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
        self.defaults.preset_for(r.info.kind == lightcraft_catalog::MediaKind::Raw, &r.info.meta.camera)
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

    /// The read keeps the image Auto measures, not the thumbnail: the same Auto, in a quarter of the memory.
    #[test]
    fn a_reduced_read_gives_the_auto_of_the_whole_thumbnail() {
        let (full, info) = thumbnail();
        let read = AutoRead::new(DecodedSource::new(full.clone(), Some(info.clone())), false);
        let kept = &read.src.image;
        assert!(read.reduced && kept.width.max(kept.height) <= MEASURED_EDGE, "{}x{}", kept.width, kept.height);
        assert!(kept.data.len() * 3 < full.data.len(), "{} of {} pixels", kept.data.len(), full.data.len());
        let own = |image: &Rgb32f| {
            let mut d = DevelopSettings::default();
            crate::work_out_auto_wb(image, &info, &mut d);
            d.wb
        };
        assert_eq!(own(kept), own(&full));
        assert_ne!((own(&full).temp, own(&full).tint), (info.as_shot_temp, info.as_shot_tint), "the photo has an Auto of its own");
    }

    /// A negative conversion is not linear: settings that have one are not measured on the reduced image.
    #[test]
    fn a_reduced_read_is_not_used_for_a_negative_conversion() {
        let (full, info) = thumbnail();
        let s = crate::Session::new();
        let p = lightcraft_catalog::Photo::new(
            lightcraft_catalog::PhotoId(1),
            lightcraft_catalog::Source::File { path: "x.dng".into() },
            "x.dng",
            "DNG",
            512,
            341,
            "2026-01-01T00:00:00",
        );
        let mut negative = DevelopSettings::default();
        negative.negative.enabled = true;
        let reduced = AutoRead::new(DecodedSource::new(full.clone(), Some(info.clone())), false);
        assert!(reduced.for_settings(&s, &p, &DevelopSettings::default()).is_some());
        assert!(reduced.for_settings(&s, &p, &negative).is_none());
        let whole = AutoRead::new(DecodedSource::new(full, Some(info)), true);
        assert!(whole.for_settings(&s, &p, &negative).is_some());
    }
}
