//! The measurement of the negative scans an import converts.
//!
//! A photo whose settings come out of the import with Convert Negative on and no measurement is measured as
//! `develop.negative` measures a photo it switches on: on the preview-size scan, inside the photo's crop and orientation,
//! with its own measurement border and balance choice. The scan is read in [`ImportJob::prepare`] (on the import's
//! worker), with the settings the worker predicts for the file; a file holds only the measurement and the inputs it was
//! made with ([`ScanRead`]), never the pixels. [`commit_prepared`](super::commit_prepared) stores the measurement when
//! the settings the photo ends with still have those inputs ([`store`]).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::job::{PreparedItem, ReadyFile};
use super::{ImportDefaults, Photo, PhotoId, Source};
use crate::media::{FileLoader, SourceRef};
use lightcraft_develop::{DevelopSettings, NegativeMeasurement, Preset};
use lightcraft_raw::dcp::DcpProfile;

/// What a measurement of a scan reads of the photo's settings: the framing the scan is measured in, the balance choice
/// and border, and what the scan is decoded with.
#[derive(Clone, Debug, PartialEq)]
struct ScanInputs {
    orientation: lightcraft_geom::Orientation,
    crop: lightcraft_develop::Crop,
    border: f64,
    neutral: bool,
    /// The imported camera profile the scan is decoded with.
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
/// out on the positive). `Some(reason)`: the settings convert the photo, and it has no measurement.
pub(super) fn store(read: Option<ScanRead>, p: &mut Photo) -> Option<String> {
    if p.is_video() || !needs_measuring(&p.develop) {
        return None;
    }
    let read = match read {
        Some(read) if read.inputs == ScanInputs::of(&p.develop) => read,
        Some(_) => return Some(CHANGED.into()),
        None => return Some("the scan was not read".into()),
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
    /// The imported camera profiles, as a decode takes them.
    profiles: HashMap<String, (String, Arc<DcpProfile>)>,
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
            profiles: s.media.camera_profiles_by_id(),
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
    fn predicted(&self, r: &ReadyFile) -> Photo {
        let info = &r.info;
        let name = std::path::Path::new(&r.stored).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| r.path.clone());
        let mut p = Photo::new(PhotoId(0), Source::File { path: r.stored.clone() }, &name, &info.format, info.width, info.height, &self.now);
        p.kind = info.kind;
        p.as_shot_wb = info.as_shot_wb;
        p.embedded_lens = info.embedded_lens.map(Box::new);
        p.proraw_local_tone = info.proraw_local_tone;
        p.set_preview_only(info.preview_only.clone());
        p.meta = info.meta.clone();
        super::defaults::apply_default_look(&self.defaults, &self.presets, &mut p);
        if let Some(sc) = &r.sidecar {
            let develop = crate::sidecar::SidecarData { develop: sc.develop.clone(), ..Default::default() };
            crate::sidecar::merge_into(&mut p, &develop, &self.now);
        }
        if let Some(preset) = &self.preset {
            p.develop = Arc::new(crate::presets::apply_preset_to_photo(preset, &p.develop, None, 1.0, &crate::media::source_info(&p)));
        }
        if !self.recipe.is_empty() {
            let mut d = (*p.develop).clone();
            for (id, v) in &self.recipe {
                lightcraft_develop::controls::set(&mut d, id, *v);
            }
            p.develop = Arc::new(d);
        }
        p
    }

    /// Measure the scan of every ready file in `items` whose settings will convert a negative without a measurement, a few
    /// at a time: a scan is decoded, measured and dropped before the next one is started. A file that can't be read, or
    /// whose frame has no tonal range, gets the reason instead of a measurement (it imports converted).
    ///
    /// A Cancel stops the reading. A file that was to be measured and was not is not imported unmeasured: it comes back
    /// as a failure (its copy, if a Move placed one, is rolled back), and the result is `true`: the batch is cut short.
    pub(super) fn read(&self, items: &mut [PreparedItem], cancel: &std::sync::atomic::AtomicBool) -> bool {
        use rayon::prelude::*;
        use std::sync::atomic::Ordering::Relaxed;
        let mut asked: Vec<(usize, SourceRef, Arc<DevelopSettings>)> = Vec::new();
        for (i, it) in items.iter().enumerate() {
            let PreparedItem::Ready(r) = it else { continue };
            if !self.may_convert(r) {
                continue;
            }
            let p = self.predicted(r);
            if p.is_video() || !needs_measuring(&p.develop) {
                continue;
            }
            let from = SourceRef::File {
                path: r.stored.clone(),
                max_edge: crate::cmd::SCAN.max_edge(),
                loader: self.loader.clone(),
                fallback: None,
                denoise: None,
                camera_profile: ScanInputs::of(&p.develop).profile.and_then(|id| self.profiles.get(&id).cloned()),
                outliers: p.develop.removes_hot_pixels(),
                lens: crate::media::chosen_lens(&p),
                reduced: None,
            };
            asked.push((i, from, p.develop.clone()));
        }
        // (a few scans at once: each is a preview-size image until it is measured)
        let batch = rayon::current_num_threads().clamp(1, 4);
        let mut cut = false;
        for chunk in asked.chunks(batch) {
            let read: Vec<Option<ScanRead>> = chunk
                .par_iter()
                .map(|(_, from, d)| {
                    if cancel.load(Relaxed) {
                        return None;
                    }
                    let found = from.load_source().and_then(|src| crate::cmd::measure_read(&src.image, d, "library.import").map_err(|u| u.why));
                    Some(ScanRead { inputs: ScanInputs::of(d), found })
                })
                .collect();
            for ((i, from, _), read) in chunk.iter().zip(read) {
                let Some(slot) = items.get_mut(*i) else { continue };
                match read {
                    Some(read) => {
                        if let PreparedItem::Ready(r) = slot {
                            r.scan = Some(read);
                        }
                    }
                    None => {
                        cut = true;
                        if let PreparedItem::Ready(r) = std::mem::replace(slot, PreparedItem::Failed(String::new(), String::new())) {
                            if let Some(pl) = &r.placed {
                                crate::import_move::rollback(pl);
                            }
                            if let SourceRef::File { path, .. } = from {
                                log::info!("import: {path} was not measured: cancelled");
                            }
                            *slot = PreparedItem::Failed(r.path, "cancelled before its scan was measured".into());
                        }
                    }
                }
            }
        }
        cut
    }
}
