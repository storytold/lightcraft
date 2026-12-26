//! The measurement of the negative scans an import converts.
//!
//! A photo whose settings come out of the import with Convert Negative on and no measurement is measured as
//! `develop.negative` measures a photo it switches on: on the preview-size scan, inside the photo's crop and orientation,
//! with its own measurement border and balance choice. The scan is read in [`ImportJob::prepare`] (on the import's
//! worker), with the settings the worker predicts for the file (and again for its import look, when the look converts a
//! negative with other scan inputs); a file holds only the measurements and the inputs they were made with
//! ([`ScanRead`]), never the pixels. [`commit_prepared`](super::commit_prepared) stores the measurement when
//! the settings the photo ends with still have those inputs ([`store`]).

use std::sync::Arc;

use super::auto_read::{AutoRead, AutoReader, on_read_pool};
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
    infrared: bool,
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
            infrared: d.infrared && !crate::cmd::dcp_profiles::is_dcp_id(&d.profile.id),
        }
    }
}

/// The camera profile a decode of photo `p` with `inputs` uses now, as [`ScanRead::decoded_with`] names it.
fn decoded_with(s: &crate::Session, p: &Photo, inputs: &ScanInputs) -> Option<String> {
    let id = inputs.profile.as_deref().unwrap_or_default();
    s.media.camera_profile_for(p, id, inputs.infrared && p.fitted_look()).map(|(tag, _)| tag)
}

/// A file's measurement, with the inputs it was made with, or why the scan has none.
#[derive(Debug)]
pub(super) struct ScanRead {
    inputs: ScanInputs,
    /// The camera profile the scan was decoded with, as the worker's snapshot gave it (its tag,
    /// [`crate::media::MediaCache::camera_profile_of`]); `None`: the scan was decoded without one.
    decoded_with: Option<String>,
    found: Result<NegativeMeasurement, String>,
    /// The import look's own scan, when the look converts a negative with other inputs than the settings (another infrared
    /// mode, say) and so can't take this measurement. A failed look scan leaves the look unmeasured, as it was.
    look: Option<Box<ScanRead>>,
}

impl ScanRead {
    /// The measurements this read made (the settings' and the import look's) that `usable` accepts, each with the inputs it
    /// was made with.
    fn measurements(&self, usable: impl Fn(&ScanRead) -> bool) -> Vec<(&ScanInputs, NegativeMeasurement)> {
        let reads = std::iter::once(self).chain(self.look.as_deref());
        reads.filter(|r| usable(r)).filter_map(|r| r.found.as_ref().ok().map(|m| (&r.inputs, *m))).collect()
    }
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
    // (the look's own scan is stored even when the settings' failed: the look can be restored on its own)
    // (a measurement made with a camera profile that the session no longer has was made for other settings)
    let found = read.measurements(|r| r.decoded_with == decoded_with(s, p, &r.inputs));
    let put = |d: &mut Arc<DevelopSettings>| {
        if needs_measuring(d)
            && let Some((_, m)) = found.iter().find(|(inputs, _)| ScanInputs::of(d) == **inputs)
        {
            Arc::make_mut(d).negative.measured = Some(*m);
        }
    };
    put(&mut p.develop);
    p.import_look.iter_mut().for_each(put);
    p.history.iter_mut().for_each(|step| put(&mut step.settings));
    read.found.as_ref().err().cloned()
}

/// Which new photos the import measures, and with which settings: taken from the session when the job is made.
#[derive(Clone)]
pub(super) struct ScanReader {
    /// The import's own preset.
    preset: Option<Preset>,
    recipe: Vec<(String, f64)>,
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
        ScanReader {
            preset: opts.preset.clone(),
            recipe: opts.recipe.clone(),
            defaults: d.clone(),
            presets,
            luts: s.lut_profiles.clone(),
            profiles: Arc::new(s.media.camera_profiles_now()),
            loader: s.media.file_loader.clone(),
            now: (s.clock)(),
        }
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
    /// The Auto white balance of a file that may convert a negative ([`AutoReader::may_convert`]) is worked out here, once its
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
            /// The import look's own scan, when it converts a negative with other scan inputs than the settings.
            look_scan: Option<(SourceRef, Option<String>)>,
            /// The thumbnail for Auto, and the import look's thumbnail when it uses a different decode.
            auto: Option<(SourceRef, Option<SourceRef>)>,
            /// The settings the photo is predicted to end with.
            d: Arc<DevelopSettings>,
            look: Option<Arc<DevelopSettings>>,
            before_recipe: Option<Arc<DevelopSettings>>,
        }
        let mut asked: Vec<Ask> = Vec::new();
        for (i, it) in items.iter().enumerate() {
            let PreparedItem::Ready(r) = it else { continue };
            if !auto.may_convert(r) {
                continue;
            }
            let (p, before_recipe) = self.predicted(r);
            if p.is_video() {
                continue;
            }
            let scan_of = |d: &DevelopSettings| {
                let profile = self.profiles.of(&p, &d.profile.id, crate::media::uses_infrared(&p, d));
                let from = SourceRef::File {
                    path: r.stored.clone(),
                    max_edge: crate::cmd::SCAN.max_edge(),
                    loader: self.loader.clone(),
                    fallback: None,
                    denoise: None,
                    camera_profile: profile.clone(),
                    outliers: d.removes_hot_pixels(),
                    infrared: crate::media::uses_infrared(&p, d),
                    lens: crate::media::chosen_lens(&p),
                    reduced: None,
                };
                (from, profile.map(|(id, _)| id))
            };
            let scan = needs_measuring(&p.develop).then(|| scan_of(&p.develop));
            // (an import look that can't take the settings' measurement, with another infrared mode or profile, say, is
            // measured on the scan decoded for it)
            let look_scan = p
                .import_look
                .as_deref()
                .filter(|l| scan.is_some() && needs_measuring(l) && ScanInputs::of(l) != ScanInputs::of(&p.develop))
                .map(scan_of);
            let auto = auto.ask(r).map(|from| (from, auto.ask_look(r)));
            if scan.is_some() || auto.is_some() {
                asked.push(Ask { i, scan, look_scan, auto, d: p.develop, look: p.import_look, before_recipe });
            }
        }
        if asked.is_empty() {
            return false;
        }
        // (a few files at once: each is a preview-size image until it is measured; no more than the pool has
        // threads, or a batch would wait for a second round)
        let batch = on_read_pool(rayon::current_num_threads).clamp(1, 4);
        let mut cut = false;
        for chunk in asked.chunks(batch) {
            let read: Vec<Option<(Option<ScanRead>, Option<AutoRead>)>> = on_read_pool(|| {
                let read_one = |a: &Ask| {
                    if cancel.load(Relaxed) {
                        return None;
                    }
                    let measure = |(from, decoded_with): &(SourceRef, Option<String>), d: &DevelopSettings| {
                        let found = from.load_source().and_then(|src| crate::cmd::measure_read(&src.image, d, "library.import").map_err(|u| u.why));
                        ScanRead { inputs: ScanInputs::of(d), decoded_with: decoded_with.clone(), found, look: None }
                    };
                    let scan = a.scan.as_ref().map(|from| {
                        let look = a.look_scan.as_ref().zip(a.look.as_deref()).map(|(from, d)| Box::new(measure(from, d)));
                        ScanRead { look, ..measure(from, &a.d) }
                    });
                    let auto_read = a.auto.as_ref().and_then(|(from, look_from)| match from.load_source() {
                        Ok(src) => {
                            // (the settings the commit will hold, each with the measurement `store` gives it: one Auto per
                            // distinct conversion, and one result where they match)
                            let found = scan.as_ref().map(|s| s.measurements(|_| true)).unwrap_or_default();
                            let with_scan = |d: &DevelopSettings| {
                                let mut d = d.clone();
                                if needs_measuring(&d)
                                    && let Some((_, m)) = found.iter().find(|(inputs, _)| ScanInputs::of(&d) == **inputs)
                                {
                                    d.negative.measured = Some(*m);
                                }
                                d
                            };
                            let current = with_scan(&a.d);
                            let before_recipe = a.before_recipe.as_deref().map(with_scan);
                            let look = a.look.as_deref().map(with_scan);
                            let shared_look = look.as_ref().filter(|_| look_from.is_none());
                            let refs: Vec<_> = std::iter::once(&current).chain(before_recipe.as_ref()).chain(shared_look).collect();
                            let mut read = AutoRead::new_for(src, &refs);
                            if let Some((from, d)) = look_from.as_ref().zip(look.as_ref()) {
                                read.read_look(from, &[d]);
                            }
                            Some(read)
                        }
                        Err(e) => {
                            log::warn!("Auto white balance on imported photo {}: {e}", a.i);
                            None
                        }
                    });
                    Some((scan, auto_read))
                };
                chunk.par_iter().map(read_one).collect()
            });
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
