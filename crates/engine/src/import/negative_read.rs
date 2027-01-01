//! The measurement of the negative scans an import converts.
//!
//! A photo whose settings come out of the import with Convert Negative on and no measurement is measured as
//! `develop.negative` measures a photo it switches on: on the preview-size scan, inside the photo's crop and orientation,
//! with its own measurement border and balance choice. The scan is read in [`ImportJob::prepare`] (on the import's
//! worker), with the settings the worker predicts for the file (and for its import look, when the look converts a negative
//! and the settings don't, or do with other scan inputs); a file holds only the measurements and the inputs they were made
//! with ([`ScanRead`]), never the pixels. [`commit_prepared`](super::commit_prepared) stores a measurement in
//! the settings and the import look the photo ends with that still have those inputs ([`store`]). For a catalog import the
//! worker also reads the part of the scan an untouched virtual copy frames, where that is another one
//! ([`ScanRead::turned_look`]).

use std::collections::HashMap;
use std::sync::Arc;

use super::auto_read::{AutoRead, AutoReader, on_read_pool};
use super::defaults::StartDefaults;
use super::job::PreparedItem;
use super::{Photo, PhotoId, Source};
use crate::media::{FileLoader, ProbeInfo, SourceRef};
use crate::sidecar::SidecarData;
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

/// The camera profile the session decodes with for the scan inputs `inputs`, as [`ScanRead::decoded_with`] has it.
fn decoded_with(s: &crate::Session, inputs: &ScanInputs) -> Option<String> {
    inputs.profile.as_deref().and_then(|id| s.media.camera_profile_named(id)).map(|(id, _)| id)
}

/// Whether `a` and `b` frame the same part of the stored scan. A photo turned with its crop does; one turned under a crop
/// that stays put only does when the crop is symmetric (the whole scan, say).
pub(crate) fn same_scan_area(a: &DevelopSettings, b: &DevelopSettings) -> bool {
    let area = |d: &DevelopSettings| {
        let r = d.orientation.inverse().map_norm_rect(d.crop.geometry.rect);
        let (mirrored, _) = d.orientation.to_parts();
        let angle = if mirrored { -d.crop.geometry.angle } else { d.crop.geometry.angle };
        [r.x0, r.y0, r.x1, r.y1, angle]
    };
    area(a).iter().zip(area(b)).all(|(a, b)| (a - b).abs() < 1e-9)
}

/// A file's measurement, with the inputs it was made with, or why the scan has none.
#[derive(Clone, Debug)]
pub(crate) struct ScanRead {
    inputs: ScanInputs,
    /// The imported camera profile the scan was decoded with, as the worker's snapshot gave it (its id with the
    /// fingerprint of its file); `None`: the scan was decoded without one.
    decoded_with: Option<String>,
    found: Result<NegativeMeasurement, String>,
    /// The import look's own scan, when the look converts a negative with other inputs than the settings (another infrared
    /// mode, say) and so can't take this measurement. A failed look scan leaves the look unmeasured, as it was. (When
    /// only the look needs a measurement, the whole read is the look's and this is `None`.)
    look: Option<Box<ScanRead>>,
    /// A catalog import's: the scan of the import look as an untouched virtual copy takes it, under the photo's own
    /// orientation, when that frames another part of the scan than the look does.
    turned: Option<Box<TurnedLook>>,
}

/// [`ScanRead::turned`].
#[derive(Clone, Debug)]
pub(crate) struct TurnedLook {
    /// What the scan of the look's own part measured: the only measurement in the look that `read` replaces. Any other
    /// was stated (by a preset, say) and stays.
    replaces: Option<NegativeMeasurement>,
    read: ScanRead,
}

impl TurnedLook {
    /// Give the untouched virtual copy's settings `d` the measurement of the part of the scan they frame. `None`: theirs
    /// is not the one the scan of the look's part gave, and stays. Otherwise why they still have none, if they do.
    pub(crate) fn fill(&self, s: &crate::Session, d: &mut DevelopSettings) -> Option<Option<String>> {
        if d.negative.measured.is_some() && d.negative.measured != self.replaces {
            return None;
        }
        d.negative.measured = None;
        self.read.fill(d, |r| r.is_current(s));
        Some(needs_measuring(d).then(|| {
            let read = &self.read;
            let failed = read.found.as_ref().err().filter(|_| read.inputs == ScanInputs::of(d) && read.is_current(s));
            failed.cloned().unwrap_or_else(|| CHANGED.into())
        }))
    }
}

impl ScanRead {
    /// The settings' read, then the import look's own one.
    fn reads(&self) -> impl Iterator<Item = &ScanRead> {
        std::iter::once(self).chain(self.look.as_deref())
    }

    /// The measurements this read made (the settings' and the import look's) that `usable` accepts, each with the inputs it
    /// was made with.
    fn measurements(&self, usable: impl Fn(&ScanRead) -> bool) -> Vec<(&ScanInputs, NegativeMeasurement)> {
        self.reads().filter(|r| usable(r)).filter_map(|r| r.found.as_ref().ok().map(|m| (&r.inputs, *m))).collect()
    }

    /// Give `d` the measurement a `usable` scan of this read made, when `d` converts a negative without one and has the
    /// inputs that scan was measured with.
    fn fill(&self, d: &mut DevelopSettings, usable: impl Fn(&ScanRead) -> bool) {
        if !needs_measuring(d) {
            return;
        }
        let inputs = ScanInputs::of(d);
        if let Some((_, m)) = self.measurements(usable).into_iter().find(|(i, _)| **i == inputs) {
            d.negative.measured = Some(m);
        }
    }

    /// Whether the session still has the camera profile this scan was decoded with.
    fn is_current(&self, s: &crate::Session) -> bool {
        self.decoded_with == decoded_with(s, &self.inputs)
    }

    /// [`ScanRead::fill`] at the commit: a measurement made with a camera profile that the session no longer has is left
    /// out. `false`: that of the settings' scan is.
    pub(super) fn fill_current(&self, s: &crate::Session, d: &mut DevelopSettings) -> bool {
        self.fill(d, |r| r.is_current(s));
        self.is_current(s)
    }

    /// This read's [`ScanRead::turned`] one.
    pub(crate) fn turned_look(&self) -> Option<&TurnedLook> {
        self.turned.as_deref()
    }
}

/// Shown for a photo whose final settings convert it while the worker predicted another conversion or none.
const CHANGED: &str = "the settings the photo ended with were not those its scan was read for";

/// Whether `d` converts a negative and has no measurement of it.
pub(crate) fn needs_measuring(d: &DevelopSettings) -> bool {
    lightcraft_pipeline::negative::enabled(d) && d.negative.measured.is_none()
}

/// Why a new photo has no measurement after [`store`].
#[derive(Clone, Debug, Default)]
pub(crate) struct Unmeasured {
    /// Its settings convert it and have none.
    pub(crate) settings: Option<String>,
    /// The scan read for its import look, which has none, failed (a photo reset to that look is unmeasured).
    pub(crate) look: Option<String>,
}

/// Store the measurements `read` made in the settings of the new photo `p` that convert a negative without one and have the
/// inputs they were made with: its settings, its import look and its History steps (an Auto white balance is then worked
/// out on the positive). Each takes its own, whether or not the others need one. A measurement made with a camera profile
/// that the session no longer has (or has replaced) was made for other settings.
pub(crate) fn store(s: &crate::Session, read: Option<ScanRead>, p: &mut Photo) -> Unmeasured {
    if p.is_video() {
        return Unmeasured::default();
    }
    let Some(read) = read else {
        // (no read: none was asked for, the worker predicted settings that don't convert)
        return Unmeasured { settings: needs_measuring(&p.develop).then(|| CHANGED.into()), look: None };
    };
    let found = read.measurements(|r| r.is_current(s));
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
    let failed = |d: &DevelopSettings| {
        let inputs = ScanInputs::of(d);
        read.reads().find(|r| r.inputs == inputs && r.is_current(s)).and_then(|r| r.found.as_ref().err().cloned())
    };
    Unmeasured {
        settings: needs_measuring(&p.develop).then(|| failed(&p.develop).unwrap_or_else(|| CHANGED.into())),
        look: p.import_look.as_deref().filter(|l| needs_measuring(l)).and_then(failed),
    }
}

/// Which new photos the import measures, and with which settings: taken from the session when the job is made.
#[derive(Clone)]
pub(super) struct ScanReader {
    /// The import's own preset.
    preset: Option<Preset>,
    recipe: Vec<(String, f64)>,
    /// The defaults and default presets the import can apply.
    pub(super) start: Arc<StartDefaults>,
    /// The imported LUT profiles (a preset's profile made for another camera stays off the photo).
    luts: Vec<crate::cmd::lut_profiles::LutProfile>,
    /// The imported camera profiles, as a decode takes them.
    profiles: HashMap<String, (String, Arc<DcpProfile>)>,
    loader: Option<FileLoader>,
    now: String,
    /// A catalog import, whose virtual copies take a photo's import look under the photo's orientation.
    catalog: bool,
}

impl ScanReader {
    pub(super) fn new(s: &crate::Session, opts: &super::ImportOptions) -> Self {
        ScanReader {
            preset: opts.preset.clone(),
            recipe: opts.recipe.clone(),
            start: Arc::new(StartDefaults::of(s)),
            luts: s.lut_profiles.clone(),
            profiles: s.media.camera_profiles_by_id(),
            loader: s.media.file_loader.clone(),
            now: (s.clock)(),
            // (only a catalog import reads its duplicates)
            catalog: opts.read_duplicates,
        }
    }

    /// The new photo of the file `path`, `info` and `sidecar` as the commit will make it, as far as its develop settings go: the camera defaults and default
    /// preset, the sidecar, the import's preset, then its recipe (what [`commit_prepared`](super::commit_prepared) does, in
    /// that order).
    ///
    /// Also the settings each stage before the last one ended with: the commit works out their Auto white balance as well
    /// ([`OwnAuto`](super::OwnAuto)).
    fn predicted(&self, path: &str, info: &ProbeInfo, sidecar: Option<&SidecarData>) -> (Photo, Vec<Arc<DevelopSettings>>) {
        let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string());
        let mut p = Photo::new(PhotoId(0), Source::File { path: path.to_string() }, &name, &info.format, info.width, info.height, &self.now);
        p.kind = info.kind;
        p.as_shot_wb = info.as_shot_wb;
        p.embedded_lens = info.embedded_lens.map(Box::new);
        p.proraw_local_tone = info.proraw_local_tone;
        p.set_preview_only(info.preview_only.clone());
        p.meta = info.meta.clone();
        super::defaults::apply_default_look(self.start.look(), &self.luts, info.camera_detail.as_ref(), &mut p);
        if let Some(sc) = sidecar {
            let develop = SidecarData {
                develop: sc.develop.clone(),
                // (the crop and saved Upright are placed by these: without them the prediction differs from the commit)
                frame: sc.frame,
                placed_upright: sc.placed_upright,
                ..Default::default()
            };
            crate::sidecar::merge_into(&mut p, &develop, &self.luts, &self.now);
        }
        let mut on_the_way = Vec::new();
        if let Some(preset) = &self.preset {
            on_the_way.push(p.develop.clone());
            let fits = |id: &str| crate::presets::profile_fits(&self.luts, id, &p);
            let (d, _) = crate::presets::apply_preset_to_photo(preset, &p.develop, None, 1.0, &crate::media::source_info(&p), &fits);
            p.develop = Arc::new(d);
        }
        if !self.recipe.is_empty() {
            on_the_way.push(p.develop.clone());
            let mut d = (*p.develop).clone();
            for (id, v) in &self.recipe {
                lightcraft_develop::controls::set(&mut d, id, *v);
            }
            p.develop = Arc::new(d);
        }
        (p, on_the_way)
    }

    /// Whether the settings or the import look (Before) of the new photo of this file use the infrared look.
    pub(super) fn uses_infrared(&self, path: &str, info: &ProbeInfo, sidecar: Option<&SidecarData>) -> bool {
        let (p, _) = self.predicted(path, info, sidecar);
        crate::media::uses_infrared(&p, &p.develop) || crate::media::uses_infrared(&p, &p.import_defaults())
    }

    /// Whether the settings or the import look (Before) of the new photo of this file use the exposure offset its camera's own
    /// files get with an imported camera profile, if the camera has one.
    pub(super) fn uses_camera_offset(&self, path: &str, info: &ProbeInfo, sidecar: Option<&SidecarData>) -> bool {
        let (p, _) = self.predicted(path, info, sidecar);
        let profile = |id: &str| self.profiles.get(id).map(|(_, dcp)| dcp.clone());
        [&*p.develop, &p.import_defaults()].into_iter().any(|d| crate::cmd::convert::uses_camera_offset(d, profile))
    }

    /// Measure the scan of every ready file in `items` (and of every duplicate that gets a record of its own) whose settings will convert a negative without a measurement, a few
    /// at a time: a scan is decoded, measured and dropped before the next one is started. A file that can't be read, or
    /// whose frame has no tonal range, gets the reason instead of a measurement (it imports converted).
    ///
    /// The Auto white balance of a file that may convert a negative ([`AutoReader::may_convert`]) is worked out here, once its
    /// measurement is known, on the positive of its thumbnail source (the unmeasured one when the scan could not be
    /// measured): a file keeps the Auto and what it was worked out on, never the pixels.
    ///
    /// A Cancel stops the reading. A file that was to be read and was not is not imported without: it is left out of the
    /// import, not reported as a failure (what the import wrote for it, a copy or a Move's placed file and its backup, is
    /// removed), nor are the files skipped as copies of it reported as duplicates, and the result is `true`: the batch is
    /// cut short.
    pub(super) fn read(&self, auto: &AutoReader, items: &mut [PreparedItem], cancel: &std::sync::atomic::AtomicBool) -> bool {
        use rayon::prelude::*;
        use std::sync::atomic::Ordering::Relaxed;
        struct Ask {
            i: usize,
            /// The scan to measure, with the profile it is decoded with.
            scan: Option<(SourceRef, Option<String>)>,
            /// The import look's own scan, when it converts a negative and `scan` can't give it the measurement.
            look_scan: Option<(SourceRef, Option<String>)>,
            /// The scan of [`ScanRead::turned`], with the settings it is for.
            turned: Option<((SourceRef, Option<String>), Arc<DevelopSettings>)>,
            /// The thumbnail for Auto, and the import look's thumbnail when it uses a different decode.
            auto: Option<(SourceRef, Option<SourceRef>)>,
            /// The settings the photo is predicted to end with.
            d: Arc<DevelopSettings>,
            look: Option<Arc<DevelopSettings>>,
            /// The settings on the way to `d`: the commit may ask their Auto too.
            on_the_way: Vec<Arc<DevelopSettings>>,
        }
        let mut asked: Vec<Ask> = Vec::new();
        for (i, it) in items.iter().enumerate() {
            let (stored, info, sidecar, ready) = match it {
                PreparedItem::Ready(r) => (&r.stored, &r.info, r.sidecar.as_ref(), Some(r)),
                PreparedItem::Duplicate { path, file: Some(f), .. } => {
                    let Some(info) = f.probe.as_deref() else { continue };
                    (path, info, f.sidecar.as_ref(), None)
                }
                _ => continue,
            };
            if !auto.may_convert(info, sidecar) {
                continue;
            }
            let (p, on_the_way) = self.predicted(stored, info, sidecar);
            if p.is_video() {
                continue;
            }
            let scan_of = |d: &DevelopSettings| {
                let profile = ScanInputs::of(d).profile.and_then(|id| self.profiles.get(&id).cloned());
                let from = SourceRef::File {
                    path: stored.clone(),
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
            // (an import look that can't take the settings' measurement, because they need none (a sidecar states its own,
            // say) or have another infrared mode or profile, is measured on the scan decoded for it)
            let look_scan = p
                .import_look
                .as_deref()
                .filter(|l| needs_measuring(l) && (scan.is_none() || ScanInputs::of(l) != ScanInputs::of(&p.develop)))
                .map(scan_of);
            let turned = self
                .catalog
                .then(|| crate::lightroom_catalog::file_import_look(&p))
                .filter(|copy| needs_measuring(copy) && !same_scan_area(copy, &p.import_defaults()))
                .map(|copy| (scan_of(&copy), copy));
            // (a duplicate's Auto white balance is not read)
            let auto = ready.and_then(|r| auto.ask(r).map(|from| (from, auto.ask_look(r))));
            if scan.is_some() || look_scan.is_some() || auto.is_some() {
                asked.push(Ask { i, scan, look_scan, turned, auto, d: p.develop, look: p.import_look, on_the_way });
            }
        }
        if asked.is_empty() {
            return false;
        }
        // (a few files at once: each is a preview-size image until it is measured; no more than the pool has
        // threads, or a batch would wait for a second round)
        let batch = on_read_pool(rayon::current_num_threads).clamp(1, 4);
        let mut cut = false;
        let mut gone = std::collections::HashSet::new();
        for chunk in asked.chunks(batch) {
            let read: Vec<Option<(Option<ScanRead>, Option<AutoRead>)>> = on_read_pool(|| {
                let read_one = |a: &Ask| {
                    if cancel.load(Relaxed) {
                        return None;
                    }
                    let measure = |(from, decoded_with): &(SourceRef, Option<String>), d: &DevelopSettings| {
                        let found = from.load_source().and_then(|src| crate::cmd::measure_read(&src.image, d, "library.import").map_err(|u| u.why));
                        ScanRead { inputs: ScanInputs::of(d), decoded_with: decoded_with.clone(), found, look: None, turned: None }
                    };
                    let settings = a.scan.as_ref().map(|from| measure(from, &a.d));
                    let look = a.look_scan.as_ref().zip(a.look.as_deref()).map(|(from, d)| measure(from, d));
                    // (settings with the same inputs as the copy's have its scan read already)
                    let turned = a.turned.as_ref().map(|(from, d)| match &settings {
                        Some(read) if read.inputs == ScanInputs::of(d) => read.clone(),
                        _ => measure(from, d),
                    });
                    let mut scan = match settings {
                        Some(settings) => Some(ScanRead { look: look.map(Box::new), ..settings }),
                        None => look,
                    };
                    if let Some(scan) = &mut scan {
                        let look = a.look.as_deref().map(ScanInputs::of);
                        let replaces = look.and_then(|look| scan.measurements(|_| true).into_iter().find(|(i, _)| **i == look).map(|(_, m)| m));
                        scan.turned = turned.map(|read| Box::new(TurnedLook { replaces, read }));
                    }
                    let auto_read = a.auto.as_ref().and_then(|(from, look_from)| match from.load_source() {
                        Ok(src) => {
                            // (the settings the commit will hold, each with the measurement `store` gives it: one Auto per
                            // distinct conversion, and one result where they match)
                            let with_scan = |d: &Arc<DevelopSettings>| {
                                let mut d = (**d).clone();
                                if let Some(scan) = &scan {
                                    scan.fill(&mut d, |_| true);
                                }
                                d
                            };
                            let all: Vec<DevelopSettings> = std::iter::once(&a.d).chain(&a.look).chain(&a.on_the_way).map(with_scan).collect();
                            let refs: Vec<&DevelopSettings> = all.iter().collect();
                            let mut read = AutoRead::new_for(src, &refs);
                            if let Some((from, look)) = look_from.as_ref().zip(a.look.as_ref()) {
                                read.read_look(from, &[&with_scan(look)]);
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
                    Some((scan, mut auto_read)) => match slot {
                        PreparedItem::Ready(r) => {
                            if let Some(read) = &mut auto_read {
                                auto.note_profiles(r, read);
                            }
                            r.scan = scan;
                            r.auto_read = auto_read;
                        }
                        PreparedItem::Duplicate { file: Some(f), .. } => f.scan = scan,
                        _ => {}
                    },
                    None => {
                        cut = true;
                        let what = if a.scan.is_some() || a.look_scan.is_some() { "measured" } else { "read" };
                        if let Some(r) = super::job::cancel_file(items, a.i, &mut gone) {
                            log::info!("import: {} was not {what}: cancelled", r.stored);
                        }
                    }
                }
            }
        }
        super::job::cancel_copies(items, &gone);
        cut
    }
}
