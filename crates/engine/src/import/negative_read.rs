//! The measurement of the negative scans an import converts.
//!
//! A photo whose settings come out of the import with Convert Negative on and no measurement is measured as
//! `develop.negative` measures a photo it switches on: on the preview-size scan, inside the photo's crop and orientation,
//! with its own measurement border and balance choice. The scan is read in [`ImportJob::prepare`] (on the import's
//! worker), with the settings the worker predicts for the file; a file holds only the measurement and the inputs it was
//! made with ([`ScanRead`]), never the pixels. [`commit_prepared`](super::commit_prepared) stores the measurement when
//! the settings the photo ends with still have those inputs ([`store`]).

use std::collections::HashSet;
use std::sync::Arc;

use super::auto_read::{AutoRead, AutoReader};
use super::job::{PreparedItem, ReadyFile};
use super::{ImportDefaults, Photo, PhotoId, Source};
use crate::media::{CameraProfiles, FileLoader, SourceRef};
use lightcraft_develop::{DevelopSettings, NegativeMeasurement, Preset};

/// What a measurement of a scan reads of the photo's settings: the framing the scan is measured in, the balance choice
/// and border, and what the scan is decoded with.
#[derive(Clone, Debug, PartialEq)]
struct ScanInputs {
    orientation: lightcraft_geom::Orientation,
    crop: lightcraft_develop::Crop,
    border: f64,
    neutral: bool,
    /// The camera profile the settings name (none: the photo's camera's automatic one, if any, which every setting of a
    /// photo that names none shares).
    profile: Option<String>,
    /// Remove Hot Pixels (a raw's decode).
    outliers: bool,
}

impl ScanInputs {
    fn of(d: &DevelopSettings) -> Self {
        ScanInputs {
            orientation: d.orientation,
            crop: d.crop,
            border: d.negative.measure_border,
            neutral: d.negative.measure_neutral,
            profile: Some(d.profile.id.clone()).filter(|id| crate::cmd::dcp_profiles::is_dcp_id(id)),
            outliers: d.removes_hot_pixels(),
        }
    }
}

/// A file's measurement, with the inputs it was made with, or why the scan has none.
#[derive(Debug)]
pub(super) struct ScanRead {
    inputs: ScanInputs,
    /// The camera profile the scan was decoded with, as the worker's snapshot gave it (its tag,
    /// [`crate::media::MediaCache::camera_profile_of`]); `None`: the scan was decoded without one.
    decoded_with: Option<String>,
    found: Result<NegativeMeasurement, String>,
}

/// Shown for a photo whose final settings convert it while the worker predicted another conversion or none.
const CHANGED: &str = "the settings the photo ended with were not those its scan was read for";

/// Whether `d` converts a negative and has no measurement of it.
fn needs_measuring(d: &DevelopSettings) -> bool {
    lightcraft_pipeline::negative::enabled(d) && d.negative.measured.is_none()
}

/// Store the measurement `read` made in the settings of the new photo `p` that convert a negative without one and have the
/// inputs it was made with: its settings, its import look and its History steps (an Auto white balance is then worked
/// out on the positive). `Some(reason)`: the settings convert the photo, and it has no measurement. A measurement made
/// with a camera profile that the session no longer has (or has replaced) was made for other settings.
pub(super) fn store(s: &crate::Session, read: Option<ScanRead>, p: &mut Photo) -> Option<String> {
    if p.is_video() || !needs_measuring(&p.develop) {
        return None;
    }
    let read = match read {
        Some(read) if read.inputs == ScanInputs::of(&p.develop) && read.decoded_with == s.media.camera_profile_of(p).map(|(tag, _)| tag) => read,
        // (no read: none was asked for, the worker predicted settings that don't convert)
        Some(_) | None => return Some(CHANGED.into()),
    };
    let m = match read.found {
        Ok(m) => m,
        Err(why) => return Some(why),
    };
    let put = |d: &mut Arc<DevelopSettings>| {
        if needs_measuring(d) && ScanInputs::of(d) == read.inputs {
            Arc::make_mut(d).negative.measured = Some(m);
        }
    };
    put(&mut p.develop);
    p.import_look.iter_mut().for_each(put);
    p.history.iter_mut().for_each(|step| put(&mut step.settings));
    None
}

/// Which new photos the import measures, and with which settings: taken from the session when the job is made.
#[derive(Clone)]
pub(super) struct ScanReader {
    /// The import's own preset.
    preset: Option<Preset>,
    recipe: Vec<(String, f64)>,
    /// The import's own preset has a conversion.
    own_negative: bool,
    /// The default presets that have a conversion (by id).
    negative_defaults: HashSet<String>,
    defaults: ImportDefaults,
    /// The default presets the import can apply.
    presets: Vec<Preset>,
    /// The imported LUT profiles (a preset's profile made for another camera stays off the photo).
    luts: Vec<crate::cmd::lut_profiles::LutProfile>,
    /// The camera profiles, as a decode takes them (a folder's one made for another camera stays off the photo too).
    profiles: Arc<CameraProfiles>,
    loader: Option<FileLoader>,
    now: String,
}

impl ScanReader {
    pub(super) fn new(s: &crate::Session, opts: &super::ImportOptions) -> Self {
        let d = &s.import_defaults;
        let ids = [d.raw_preset.as_deref(), d.other_preset.as_deref()].into_iter().chain(d.cameras.iter().map(|c| c.preset.as_deref())).flatten();
        let presets: Vec<Preset> = ids.filter_map(|id| s.presets.iter().find(|p| p.id == id)).cloned().collect();
        let has_negative = |p: &Preset| p.settings.get("negative").is_some();
        ScanReader {
            preset: opts.preset.clone(),
            recipe: opts.recipe.clone(),
            own_negative: opts.preset.as_ref().is_some_and(has_negative),
            negative_defaults: presets.iter().filter(|p| has_negative(p)).map(|p| p.id.clone()).collect(),
            defaults: d.clone(),
            presets,
            luts: s.lut_profiles.clone(),
            profiles: Arc::new(s.media.camera_profiles_now()),
            loader: s.media.file_loader.clone(),
            now: (s.clock)(),
        }
    }

    /// Whether the settings of the new photo `r` may convert a negative: the same question [`super::auto_read`] asks to keep
    /// a read whole.
    fn may_convert(&self, r: &ReadyFile) -> bool {
        self.own_negative
            || self.defaults.preset_for(r.info.develops_raw(), &r.info.meta.camera).is_some_and(|id| self.negative_defaults.contains(id))
            || r.sidecar.as_ref().is_some_and(|sc| sc.converts_negative())
    }

    /// The new photo `r` as the commit will make it, as far as its develop settings go: the camera defaults and default
    /// preset, the sidecar, the import's preset, then its recipe (what [`commit_prepared`](super::commit_prepared) does, in
    /// that order).
    ///
    /// Also the settings of the History step the preset adds, when the recipe changes them after it.
    fn predicted(&self, r: &ReadyFile) -> (Photo, Option<Arc<DevelopSettings>>) {
        let (info, folders) = (&r.info, &self.profiles.folders.snapshot);
        let name = std::path::Path::new(&r.stored).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| r.path.clone());
        let mut p = Photo::new(PhotoId(0), Source::File { path: r.stored.clone() }, &name, &info.format, info.width, info.height, &self.now);
        p.kind = info.kind;
        p.as_shot_wb = info.as_shot_wb;
        p.embedded_lens = info.embedded_lens.map(Box::new);
        p.proraw_local_tone = info.proraw_local_tone;
        p.set_preview_only(info.preview_only.clone());
        p.meta = info.meta.clone();
        super::defaults::apply_default_look(&self.defaults, &self.presets, &self.luts, folders, info.camera_detail.as_ref(), &mut p);
        if let Some(sc) = &r.sidecar {
            let develop = crate::sidecar::SidecarData { develop: sc.develop.clone(), ..Default::default() };
            crate::sidecar::merge_into_with(&mut p, &develop, &self.luts, folders, &self.now);
        }
        if let Some(preset) = &self.preset {
            let fits = |id: &str| crate::presets::profile_fits_in(&self.luts, folders, id, crate::presets::photo_camera(&p.meta));
            let (d, _) = crate::presets::apply_preset_to_photo(preset, &p.develop, None, 1.0, &crate::media::source_info(&p), &fits);
            p.develop = Arc::new(d);
        }
        let before_recipe = (!self.recipe.is_empty()).then(|| p.develop.clone());
        if !self.recipe.is_empty() {
            let mut d = (*p.develop).clone();
            for (id, v) in &self.recipe {
                lightcraft_develop::controls::set(&mut d, id, *v);
            }
            p.develop = Arc::new(d);
        }
        (p, before_recipe)
    }

    /// Measure the scan of every ready file in `items` whose settings will convert a negative without a measurement, a few
    /// at a time: a scan is decoded, measured and dropped before the next one is started. A file that can't be read, or
    /// whose frame has no tonal range, gets the reason instead of a measurement (it imports converted).
    ///
    /// The Auto white balance of a file that may convert a negative ([`AutoReader::ask`]) is worked out here, once its
    /// measurement is known, on the positive of its thumbnail source (the unmeasured one when the scan could not be
    /// measured): a file keeps the Auto and what it was worked out on, never the pixels.
    ///
    /// A Cancel stops the reading. A file that was to be read and was not is not imported without: it comes back as a
    /// failure (what the import wrote for it, a copy or a Move's placed file and its backup, is removed), and the result is `true`: the batch is cut short.
    pub(super) fn read(&self, auto: &AutoReader, items: &mut [PreparedItem], cancel: &std::sync::atomic::AtomicBool) -> bool {
        use rayon::prelude::*;
        use std::sync::atomic::Ordering::Relaxed;
        struct Ask {
            i: usize,
            /// The scan to measure, with the profile it is decoded with.
            scan: Option<(SourceRef, Option<String>)>,
            /// The thumbnail the Auto is worked out on.
            auto: Option<SourceRef>,
            /// The one the import look's is, when that develops with another camera profile ([`AutoReader::ask_look`]).
            look: Option<SourceRef>,
            /// The settings the photo is predicted to end with.
            d: Arc<DevelopSettings>,
            /// The other settings the commit will hold the Auto of: the import look, and the History step before the recipe.
            others: Vec<Arc<DevelopSettings>>,
        }
        let mut asked: Vec<Ask> = Vec::new();
        for (i, it) in items.iter().enumerate() {
            let PreparedItem::Ready(r) = it else { continue };
            if !self.may_convert(r) {
                continue;
            }
            let (p, before_recipe) = self.predicted(r);
            if p.is_video() {
                continue;
            }
            let scan = needs_measuring(&p.develop).then(|| {
                let profile = self.profiles.of(&p, &p.develop.profile.id);
                let from = SourceRef::File {
                    path: r.stored.clone(),
                    max_edge: crate::cmd::SCAN.max_edge(),
                    loader: self.loader.clone(),
                    fallback: None,
                    denoise: None,
                    camera_profile: profile.clone(),
                    outliers: p.develop.removes_hot_pixels(),
                    lens: crate::media::chosen_lens(&p),
                    reduced: None,
                };
                (from, profile.map(|(id, _)| id))
            });
            let look = auto.ask_look(r);
            let auto = auto.ask(r).and_then(|(from, converts)| converts.then_some(from));
            if scan.is_some() || auto.is_some() {
                let others = p.import_look.iter().cloned().chain(before_recipe).collect();
                asked.push(Ask { i, scan, auto, look, d: p.develop.clone(), others });
            }
        }
        // (a few files at once: each is a preview-size image until it is measured)
        let batch = rayon::current_num_threads().clamp(1, 4);
        let mut cut = false;
        for chunk in asked.chunks(batch) {
            let read: Vec<Option<(Option<ScanRead>, Option<AutoRead>)>> = chunk
                .par_iter()
                .map(|a| {
                    if cancel.load(Relaxed) {
                        return None;
                    }
                    let scan = a.scan.as_ref().map(|(from, decoded_with)| {
                        let found =
                            from.load_source().and_then(|src| crate::cmd::measure_read(&src.image, &a.d, "library.import").map_err(|u| u.why));
                        ScanRead { inputs: ScanInputs::of(&a.d), decoded_with: decoded_with.clone(), found }
                    });
                    let auto_read = a.auto.as_ref().and_then(|from| match from.load_source() {
                        Ok(src) => {
                            // (the settings the commit will hold, each with the measurement `store` gives it: one Auto per
                            // distinct conversion, and one result where they match)
                            let found = scan.as_ref().and_then(|s| s.found.as_ref().ok().map(|m| (&s.inputs, *m)));
                            let with_scan = |d: &Arc<DevelopSettings>| {
                                let mut d = (**d).clone();
                                if let Some((inputs, m)) = &found
                                    && needs_measuring(&d)
                                    && ScanInputs::of(&d) == **inputs
                                {
                                    d.negative.measured = Some(*m);
                                }
                                d
                            };
                            let all: Vec<DevelopSettings> = std::iter::once(&a.d).chain(&a.others).map(with_scan).collect();
                            let refs: Vec<&DevelopSettings> = all.iter().collect();
                            let mut read = AutoRead::new_for(src, &refs);
                            // (the look's read is only that: its failure leaves the look on the preset's numbers)
                            read.look = a.look.as_ref().and_then(|l| l.load_source().ok()).map(|src| Box::new(AutoRead::new_for(src, &refs)));
                            Some(read)
                        }
                        Err(e) => {
                            log::warn!("Auto white balance on imported photo {}: {e}", a.i);
                            None
                        }
                    });
                    Some((scan, auto_read))
                })
                .collect();
            for (a, read) in chunk.iter().zip(read) {
                let Some(slot) = items.get_mut(a.i) else { continue };
                match read {
                    Some((scan, auto_read)) => {
                        if let PreparedItem::Ready(r) = slot {
                            r.scan = scan;
                            r.auto_read = auto_read;
                        }
                    }
                    None => {
                        cut = true;
                        let what = if a.scan.is_some() { "measured" } else { "read" };
                        if let PreparedItem::Ready(r) = std::mem::replace(slot, PreparedItem::Cancelled) {
                            r.undo_disk();
                            log::info!("import: {} was not {what}: cancelled", r.stored);
                        }
                    }
                }
            }
        }
        cut
    }
}
