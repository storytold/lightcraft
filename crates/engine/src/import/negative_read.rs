//! The measurement of the negative scans an import converts.
//!
//! A photo whose settings come out of the import with Convert Negative on and no measurement is measured as
//! `develop.negative` measures a photo it switches on: on the preview-size scan, inside the photo's crop and orientation,
//! with its own measurement border and balance choice. The scan is read in [`ImportJob::prepare`] (on the import's
//! worker), with the settings the worker predicts for the file (and again for its import look, when the look converts a
//! negative with other scan inputs); a file holds only the measurements and the inputs they were made with
//! ([`ScanRead`]), never the pixels. [`commit_prepared`](super::commit_prepared) stores the measurement when
//! the settings the photo ends with still have those inputs ([`store`]).

use std::collections::HashMap;
use std::sync::Arc;

use super::auto_read::{AutoRead, AutoReader, on_read_pool};
use super::defaults::StartDefaults;
use super::job::PreparedItem;
use super::{Photo, PhotoId, Source};
use crate::media::{FileLoader, ProbeInfo, SourceRef};
use crate::sidecar::SidecarData;
use lightcraft_develop::{DevelopSettings, NegativeMeasurement, Preset};
use lightcraft_pipeline::negative::Channels;
use lightcraft_raw::dcp::DcpProfile;

/// What a measurement of a scan reads of the photo's settings: the framing the scan is measured in, the balance choice
/// and border, the channels it is measured in, whether the holder is left out, and what the scan is decoded with.
#[derive(Clone, Debug, PartialEq)]
struct ScanInputs {
    orientation: lightcraft_geom::Orientation,
    crop: lightcraft_develop::Crop,
    border: f64,
    neutral: bool,
    channels: Channels,
    /// Whether what the scan shows beside the film is left out.
    leaves_out_holder: bool,
    /// The imported camera profile the scan is decoded with.
    profile: Option<String>,
    /// Remove Hot Pixels (a raw's decode).
    outliers: bool,
    infrared: bool,
}

impl ScanInputs {
    /// `raw`: the scan is a raw.
    fn of(d: &DevelopSettings, raw: bool) -> Self {
        ScanInputs {
            orientation: d.orientation,
            crop: d.crop,
            border: d.negative.measure_border,
            neutral: d.negative.measure_neutral,
            channels: Channels::of(d, raw),
            leaves_out_holder: lightcraft_pipeline::negative::leaves_out_holder(d),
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

/// A file's measurement, with the inputs it was made with, or why the scan has none.
#[derive(Debug)]
pub(super) struct ScanRead {
    inputs: ScanInputs,
    /// The scan is a raw.
    raw: bool,
    /// The imported camera profile the scan was decoded with, as the worker's snapshot gave it (its id with the
    /// fingerprint of its file); `None`: the scan was decoded without one.
    decoded_with: Option<String>,
    found: Result<NegativeMeasurement, String>,
    /// The import look's own scan, when the look converts a negative with other inputs than the settings (another infrared
    /// mode, say) and so can't take this measurement. A failed look scan leaves the look unmeasured, as it was.
    look: Option<Box<ScanRead>>,
}

impl ScanRead {
    /// Whether a measurement with the settings `d` has the inputs of this one.
    fn fits(&self, d: &DevelopSettings) -> bool {
        self.inputs == ScanInputs::of(d, self.raw)
    }

    /// The measurements this read made (the settings' and the import look's) that `usable` accepts, each with its read.
    fn measurements(&self, usable: impl Fn(&ScanRead) -> bool) -> Vec<(&ScanRead, NegativeMeasurement)> {
        let reads = std::iter::once(self).chain(self.look.as_deref());
        reads.filter(|r| usable(r)).filter_map(|r| r.found.as_ref().ok().map(|m| (r, *m))).collect()
    }

    /// Give `d` the measurement a `usable` scan of this read made, when `d` converts a negative without one and has the
    /// inputs that scan was measured with.
    fn fill(&self, d: &mut DevelopSettings, usable: impl Fn(&ScanRead) -> bool) {
        if !needs_measuring(d) {
            return;
        }
        if let Some((_, m)) = self.measurements(usable).into_iter().find(|(r, _)| r.fits(d)) {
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
        Some(read) if read.fits(&p.develop) && read.is_current(s) => read,
        // (no read: none was asked for, the worker predicted settings that don't convert)
        Some(_) | None => return Some(CHANGED.into()),
    };
    // (the look's own scan is stored even when the settings' failed: the look can be restored on its own)
    // (a measurement made with a camera profile that the session no longer has was made for other settings)
    let found = read.measurements(|r| r.is_current(s));
    let put = |d: &mut Arc<DevelopSettings>| {
        if needs_measuring(d)
            && let Some((_, m)) = found.iter().find(|(r, _)| r.fits(d))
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
    /// The defaults and default presets the import can apply.
    pub(super) start: Arc<StartDefaults>,
    /// The imported LUT profiles (a preset's profile made for another camera stays off the photo).
    luts: Vec<crate::cmd::lut_profiles::LutProfile>,
    /// The imported camera profiles, as a decode takes them.
    profiles: HashMap<String, (String, Arc<DcpProfile>)>,
    loader: Option<FileLoader>,
    now: String,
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

    /// Measure the scan of every ready file in `items` whose settings will convert a negative without a measurement, a few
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
            /// The photo is a raw, for a decoder that doesn't say.
            raw: bool,
            /// The scan to measure, with the profile it is decoded with.
            scan: Option<(SourceRef, Option<String>)>,
            /// The import look's own scan, when it converts a negative with other scan inputs than the settings.
            look_scan: Option<(SourceRef, Option<String>)>,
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
            let PreparedItem::Ready(r) = it else { continue };
            if !auto.may_convert(r) {
                continue;
            }
            let (p, on_the_way) = self.predicted(&r.stored, &r.info, r.sidecar.as_ref());
            if p.is_video() {
                continue;
            }
            let raw = crate::media::source_info(&p).raw;
            let scan_of = |d: &DevelopSettings| {
                let profile = ScanInputs::of(d, raw).profile.and_then(|id| self.profiles.get(&id).cloned());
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
                .filter(|l| scan.is_some() && needs_measuring(l) && ScanInputs::of(l, raw) != ScanInputs::of(&p.develop, raw))
                .map(scan_of);
            let auto = auto.ask(r).map(|from| (from, auto.ask_look(r)));
            if scan.is_some() || auto.is_some() {
                asked.push(Ask { i, raw, scan, look_scan, auto, d: p.develop, look: p.import_look, on_the_way });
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
                        let src = from.load_source();
                        let raw = src.as_ref().ok().and_then(|src| src.info.as_ref()).map_or(a.raw, |i| i.raw);
                        let found = src.and_then(|src| crate::cmd::measure_read(&src.image, raw, d, "library.import").map_err(|u| u.why));
                        ScanRead { inputs: ScanInputs::of(d, raw), raw, decoded_with: decoded_with.clone(), found, look: None }
                    };
                    let scan = a.scan.as_ref().map(|from| {
                        let look = a.look_scan.as_ref().zip(a.look.as_deref()).map(|(from, d)| Box::new(measure(from, d)));
                        ScanRead { look, ..measure(from, &a.d) }
                    });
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
                    Some((scan, mut auto_read)) => {
                        if let PreparedItem::Ready(r) = slot {
                            if let Some(read) = &mut auto_read {
                                auto.note_profiles(r, read);
                            }
                            r.scan = scan;
                            r.auto_read = auto_read;
                        }
                    }
                    None => {
                        cut = true;
                        let what = if a.scan.is_some() { "measured" } else { "read" };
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
