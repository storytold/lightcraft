//! Fit Color Grading to a reference's rendered SDR palette and tone distribution.

use std::sync::Arc;

use lightcraft_catalog::PhotoId;
use lightcraft_color::{
    REC2020, SRGB,
    perceptual::{oklab_from_2020, oklab_to_2020},
    transfer::decode_srgb8,
};
use lightcraft_develop::{ColorGrading, DevelopSettings, Wheel};
use lightcraft_pipeline::{Rendered, colorops::ColorOps};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, f64_req, photo_id};
use crate::{EngineError, Result, Session, media::RenderJob};

pub const COMMAND: &str = "develop.matchReferenceColors";
pub const CANCELLED: &str = "Color matching cancelled.";
const LABEL: &str = "Match Reference Colors";
const EDGE: usize = 192;
const BANDS: usize = 7;
const STALE: &str = "The target or reference photo changed. Try matching again.";
const EMPTY: &str = "The photo has no usable pixels for color matching.";
const CONTROL_LIMIT: f64 = 30.0;

#[derive(Clone, Copy)]
pub struct Request {
    pub target: PhotoId,
    pub reference: PhotoId,
    pub strength: f64,
}

impl Request {
    pub fn parse(s: &Session, params: &Value) -> Result<Self> {
        let target = photo_id(params, COMMAND)?.or(s.active()).ok_or_else(|| bad(COMMAND, "Select a target photo."))?;
        let reference =
            params.get("referenceId").and_then(Value::as_u64).map(PhotoId).ok_or_else(|| bad(COMMAND, "referenceId must be a photo ID"))?;
        let strength = if params.get("strength").is_some() { f64_req(params, "strength", COMMAND)? } else { 100.0 };
        validate_strength(strength)?;
        Ok(Self { target, reference, strength })
    }

    fn validate(&self, s: &Session) -> Result<()> {
        if self.target == self.reference {
            return Err(bad(COMMAND, "Choose a reference photo different from the target."));
        }
        if s.catalog.photo(self.target).is_none_or(|p| p.deleted || p.is_video()) {
            return Err(bad(COMMAND, "Choose a target still photo in the library."));
        }
        if s.catalog.photo(self.reference).is_none_or(|p| p.deleted || p.is_video()) {
            return Err(bad(COMMAND, "Choose a reference still photo in the library."));
        }
        if s.interaction.as_ref().is_some_and(|i| i.photo == self.target || i.photo == self.reference) {
            return Err(bad(COMMAND, "Finish adjusting the photos before matching their colors."));
        }
        if s.develop_of(self.target).is_some_and(|d| !d.section_enabled("color")) {
            return Err(bad(COMMAND, "Turn on the target photo’s Color section to match its colors."));
        }
        Ok(())
    }

    pub fn prepare(self, s: &mut Session) -> Result<Prepared> {
        self.validate(s)?;
        let jobs = [sample_job(s, self.target)?, sample_job(s, self.reference)?];
        let keys = jobs.each_ref().map(|job| job.key);
        Ok(Prepared { request: self, jobs, keys, library: s.library_generation() })
    }
}

fn validate_strength(strength: f64) -> Result<()> {
    if (0.0..=100.0).contains(&strength) { Ok(()) } else { Err(bad(COMMAND, "strength must be between 0 and 100")) }
}

fn sample_job(s: &mut Session, id: PhotoId) -> Result<RenderJob> {
    let mut job = s.render_job(id, EDGE, EDGE, false, true).ok_or_else(|| bad(COMMAND, STALE))?;
    job.request.alpha = true;
    job.needs_look = true;
    Ok(job)
}

pub struct Prepared {
    request: Request,
    jobs: [RenderJob; 2],
    keys: [u64; 2],
    library: u64,
}

impl Prepared {
    /// Decode only on the caller's worker. A failed or cancelled sample produces no proposal.
    pub fn run(self, progress: Option<&crate::activity::TaskHandle>) -> Result<Proposal> {
        let [target, reference] = self.jobs;
        let original = target.settings.clone();
        let measure = |job: RenderJob, failed, done| {
            if progress.is_some_and(crate::activity::TaskHandle::is_cancelled) {
                return Err(EngineError::Cancelled(CANCELLED.into()));
            }
            let rendered = job.run().rendered.map_err(|detail| {
                log::warn!("{COMMAND}: {failed} {detail}");
                bad(COMMAND, failed)
            })?;
            let sample = summarize(&rendered).ok_or_else(|| bad(COMMAND, EMPTY))?;
            if let Some(progress) = progress {
                progress.progress(done, 2);
            }
            Ok(sample)
        };
        let target = measure(target, "Could not render the target photo for color matching.", 1)?;
        let reference = measure(reference, "Could not render the reference photo for color matching.", 2)?;
        let correction = fit(&original, target, reference);
        Ok(Proposal { request: self.request, original, correction, keys: self.keys, library: self.library })
    }
}

pub struct Proposal {
    request: Request,
    original: Arc<DevelopSettings>,
    correction: [f64; 9],
    keys: [u64; 2],
    library: u64,
}

impl Proposal {
    pub fn target(&self) -> PhotoId {
        self.request.target
    }

    pub fn has_changes(&self) -> bool {
        self.correction.iter().any(|&value| value != 0.0)
    }

    pub fn validate(&self, s: &mut Session) -> Result<()> {
        if s.library_generation() != self.library {
            return Err(bad(COMMAND, STALE));
        }
        self.request.validate(s)?;
        let keys = [sample_job(s, self.request.target)?.key, sample_job(s, self.request.reference)?.key];
        if keys != self.keys {
            return Err(bad(COMMAND, STALE));
        }
        Ok(())
    }

    /// Settings for a temporary preview or the final edit, always based on the same starting edit.
    pub fn settings(&self, strength: f64) -> Result<DevelopSettings> {
        validate_strength(strength)?;
        let mut settings = (*self.original).clone();
        settings.grading = compose(settings.grading, self.correction, strength / 100.0);
        Ok(settings)
    }

    pub fn apply(&self, s: &mut Session, strength: f64) -> Result<Value> {
        self.validate(s)?;
        let settings = self.settings(strength)?;
        let changed = strength > 0.0 && self.has_changes() && settings.grading != self.original.grading;
        if changed {
            let op = s.develop_history_op(self.target(), settings, LABEL, Some(self.original.clone()));
            s.commit_keeping_wb(LABEL, op)?;
        }
        Ok(self.result(changed))
    }

    fn result(&self, changed: bool) -> Value {
        json!({"id": self.request.target.0, "referenceId": self.request.reference.0, "changed": changed})
    }
}

pub fn command(s: &mut Session, p: &Value) -> Result<Value> {
    let request = Request::parse(s, p)?;
    if request.strength == 0.0 {
        request.validate(s)?;
        return Ok(json!({"id": request.target.0, "referenceId": request.reference.0, "changed": false}));
    }
    request.prepare(s)?.run(None)?.apply(s, request.strength)
}

/// Present the command's plain message in the UI, where the command ID is already known.
pub fn message(error: &EngineError) -> String {
    match error {
        EngineError::BadParams { cmd, msg } if cmd == COMMAND => msg.clone(),
        _ => error.to_string(),
    }
}

pub(super) fn specs() -> Vec<CommandSpec> {
    vec![cmd!(
        "develop.matchReferenceColors",
        "Match Reference Colors",
        [],
        None,
        "{id?: photoId, referenceId: photoId, strength?: 0..100 (default 100)} → {id, referenceId, changed}. Fit a global SDR color and tone correction to the reference photo's edited crop and apply it as one Color Grading edit to the target (active unless id is given). An open window reports pending while it analyzes the photos in the background.",
        always,
        command
    )]
}

type Sample = [[f32; 3]; BANDS];

/// Equal-coverage lightness bands, leaving out the lightest and darkest 5% by coverage. Sorting
/// by lightness pairs tonal ranks across different exposures without spatial correspondence.
fn summarize(rendered: &Rendered) -> Option<Sample> {
    let matrix = SRGB.to_space(&REC2020);
    let mut pixels: Vec<_> = rendered
        .image
        .data
        .iter()
        .enumerate()
        .filter_map(|(i, &[r, g, b, a])| {
            let weight = rendered.alpha.as_ref().map_or(f32::from(a) / 255.0, |alpha| alpha.data.get(i).copied().unwrap_or(0.0));
            (weight.is_finite() && weight > 0.0).then(|| {
                let rgb = matrix.apply([r, g, b].map(|v| f64::from(decode_srgb8(v)))).map(|v| v as f32);
                (oklab_from_2020(rgb), f64::from(weight.min(1.0)))
            })
        })
        .collect();
    let total: f64 = pixels.iter().map(|(_, weight)| weight).sum();
    if total == 0.0 {
        return None;
    }
    // Break equal-lightness ties in color order so spatial rearrangements of the same palette
    // yield the same summaries.
    pixels.sort_unstable_by(|(a, _), (b, _)| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])).then(a[2].total_cmp(&b[2])));
    let band_width = total * 0.9 / BANDS as f64;
    let start = total * 0.05;
    let mut sums = [[0.0; 3]; BANDS];
    let mut covered: f64 = 0.0;
    for (lab, weight) in pixels {
        let next = covered + weight;
        for (i, sum) in sums.iter_mut().enumerate() {
            let left = start + i as f64 * band_width;
            let overlap = (next.min(left + band_width) - covered.max(left)).max(0.0) / band_width;
            for (sum, component) in sum.iter_mut().zip(lab) {
                *sum += f64::from(component) * overlap;
            }
        }
        covered = next;
    }
    Some(sums.map(|lab| lab.map(|v| v as f32)))
}

/// Compose in hue/saturation vector space so a correction can add to or cancel an existing
/// tint. Luminance is additive. The global wheel, blending and balance are independent.
fn compose(mut grading: ColorGrading, correction: [f64; 9], strength: f64) -> ColorGrading {
    if strength == 0.0 {
        return grading;
    }
    for (wheel, &[x, y, lum]) in [&mut grading.shadows, &mut grading.midtones, &mut grading.highlights].into_iter().zip(correction.as_chunks::<3>().0)
    {
        let Wheel { hue, sat, lum: before } = *wheel;
        if x != 0.0 || y != 0.0 {
            let delta = CONTROL_LIMIT / x.hypot(y).max(CONTROL_LIMIT);
            let (sin, cos) = hue.to_radians().sin_cos();
            let (a0, b0) = (sat * cos, sat * sin);
            let (a1, b1) = (a0 + x * delta, b0 + y * delta);
            let cap = 100.0 / a1.hypot(b1).max(100.0);
            let (a, b) = (a0 + strength * (a1 * cap - a0), b0 + strength * (b1 * cap - b0));
            wheel.sat = a.hypot(b).min(100.0);
            if wheel.sat > f64::EPSILON {
                wheel.hue = b.atan2(a).to_degrees().rem_euclid(360.0);
            }
        }
        if lum != 0.0 {
            let fitted = (before + lum).clamp(-100.0, 100.0);
            wheel.lum = (before + strength * (fitted - before)).clamp(-100.0, 100.0);
        }
    }
    grading
}

fn fit(settings: &DevelopSettings, target: Sample, reference: Sample) -> [f64; 9] {
    // Estimate the change from the target's existing grade. The rendered SDR band means are
    // proxies for the grading stage's input, so this is a bounded starting point for adjustment.
    let mut probe = DevelopSettings { process: settings.process, grading: settings.grading, ..Default::default() };
    let rgb = target.map(oklab_to_2020);
    let response = |probe: &DevelopSettings| {
        let ops = ColorOps::new(probe);
        rgb.map(|rgb| oklab_from_2020(ops.apply(rgb, 0.0, 0.0)))
    };
    let baseline = response(&probe);
    let desired: Sample = std::array::from_fn(|i| {
        let [l, a, b] = std::array::from_fn(|j| reference[i][j] - target[i][j]);
        [l.clamp(-0.12, 0.12), a.clamp(-0.08, 0.08), b.clamp(-0.08, 0.08)]
    });

    let mut loss = |correction: [f64; 9]| {
        probe.grading = compose(settings.grading, correction, 1.0);
        let adjusted = response(&probe);
        let error: f32 = (0..BANDS)
            .map(|i| {
                let [l, a, b] = std::array::from_fn(|j| adjusted[i][j] - baseline[i][j] - desired[i][j]);
                l * l + 2.0 * (a * a + b * b)
            })
            .sum();
        // Penalize large controls, especially where the sample has little tonal coverage.
        f64::from(error) + 0.0005 * correction.iter().map(|v| (v / CONTROL_LIMIT).powi(2)).sum::<f64>()
    };

    let mut best = [0.0; 9];
    let mut score = loss(best);
    for step in [12.0, 6.0, 3.0, 1.0] {
        for axis in 0..best.len() {
            let origin = best;
            for delta in [-step, step] {
                let mut candidate = origin;
                candidate[axis] = (origin[axis] + delta).clamp(-CONTROL_LIMIT, CONTROL_LIMIT);
                let error = loss(candidate);
                if error < score {
                    (best, score) = (candidate, error);
                }
            }
        }
    }
    best
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use lightcraft_catalog::{Op, Photo, Source};
    use lightcraft_develop::Process;
    use lightcraft_raster::Rgba8;

    fn ramp() -> Sample {
        std::array::from_fn(|i| [0.22 + 0.1 * i as f32, 0.0, 0.0])
    }

    #[test]
    fn equal_samples_keep_the_original_grading() {
        let mut settings = DevelopSettings::default();
        settings.grading.shadows = Wheel { hue: 230.0, sat: 16.0, lum: -12.0 };
        let correction = fit(&settings, ramp(), ramp());
        assert_eq!(compose(settings.grading, correction, 1.0), settings.grading);
    }

    #[test]
    fn fit_moves_shadows_and_highlights_toward_the_reference_tints_and_tones() {
        let settings = DevelopSettings { process: Process::V18.version(), ..Default::default() };
        let target = ramp();
        let mut reference = target;
        for (i, [lightness, _, blue_yellow]) in reference.iter_mut().enumerate() {
            *lightness += 0.035;
            *blue_yellow = -0.03 + 0.01 * i as f32;
        }
        let correction = fit(&settings, target, reference);
        let changed = DevelopSettings { grading: compose(settings.grading, correction, 1.0), ..settings };
        let ops = ColorOps::new(&changed);
        let corrected = target.map(|lab| oklab_from_2020(ops.apply(oklab_to_2020(lab), 0.0, 0.0)));
        assert!(corrected[0][2] < target[0][2], "{corrected:?}");
        assert!(corrected[BANDS - 1][2] > target[BANDS - 1][2], "{corrected:?}");
        let tone_error = |sample: Sample| sample.iter().zip(reference).map(|(x, r)| (x[0] - r[0]).abs()).sum::<f32>();
        assert!(tone_error(corrected) < tone_error(target));
    }

    /// Procedural test images contain only a neutral or warm ramp, with configurable opacity.
    fn add_png(s: &mut Session, dir: &std::path::Path, name: &str, warm: bool, alpha: u8) -> PhotoId {
        let path = dir.join(name);
        let data = (0..32 * 24)
            .map(|i| {
                let v = 40 + (i % 32) as u8 * 5;
                if warm { [v + 28, v + 10, v - 12, alpha] } else { [v, v, v, alpha] }
            })
            .collect();
        let image = Rgba8 { width: 32, height: 24, data };
        let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&image), &Default::default()).unwrap();
        std::fs::write(&path, png).unwrap();
        let id = s.catalog.alloc_photo_id();
        let photo = Photo::new(id, Source::File { path: path.to_string_lossy().into_owned() }, name, "PNG", 32, 24, "2026-01-01T00:00:00");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        id
    }

    #[test]
    fn command_is_one_target_only_edit_and_transparent_reference_fails_atomically() {
        let dir = std::env::temp_dir().join(format!("lc-reference-match-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut s = Session::new().with_fs();
        let target = add_png(&mut s, &dir, "target.png", false, 255);
        let reference = add_png(&mut s, &dir, "warm.png", true, 255);
        let transparent = add_png(&mut s, &dir, "transparent.png", true, 0);

        s.selection = crate::Selection { ids: vec![target, reference], active: Some(target) };
        s.auto_sync = true;
        let mut target_settings = (*s.develop_of(target).unwrap()).clone();
        target_settings.light.exposure = 0.25;
        target_settings.grading.global = Wheel { hue: 90.0, sat: 8.0, lum: 0.0 };
        s.apply_silent(Op::SetDevelop { id: target, settings: Arc::new(target_settings), label: "Setup".into(), edited: None }).unwrap();
        let target_before = s.develop_of(target).unwrap();
        let reference_before = s.develop_of(reference).unwrap();
        let undo = s.undo.len();

        for params in [json!({"referenceId": transparent.0}), json!({"referenceId": target.0}), json!({"referenceId": reference.0, "strength": 110})]
        {
            assert!(s.execute(COMMAND, &params).is_err(), "{params}");
            assert_eq!(s.develop_of(target).unwrap(), target_before);
            assert_eq!(s.undo.len(), undo);
        }
        assert_eq!(s.execute(COMMAND, &json!({"referenceId": reference.0, "strength": 0})).unwrap()["changed"], false);
        assert_eq!(s.undo.len(), undo);

        let matched = s.execute(COMMAND, &json!({"id": target.0, "referenceId": reference.0})).unwrap();
        assert_eq!(matched["changed"], true);
        assert_eq!(s.undo.len(), undo + 1);
        assert_eq!(s.develop_of(reference).unwrap(), reference_before);
        let mut edited = (*s.develop_of(target).unwrap()).clone();
        assert_eq!(edited.grading.global, target_before.grading.global);
        edited.grading = target_before.grading;
        assert_eq!(edited, *target_before);

        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(s.develop_of(target).unwrap(), target_before);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
