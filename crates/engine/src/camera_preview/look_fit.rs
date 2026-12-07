use super::colour::{PROXY, file_local_look};
use super::mono::{fit_tone_only_with, monochrome};
use super::pairs::{Attempt, TONE_FITS, fit_attempt, fit_partial, search_ordered};
use super::proxy::{CLIP_TOLERANCE, Cr3Framing, LensGeometry, MIN_PREVIEW_FRACTION, extend_tone, proxies, structure_agrees};
use super::tone::{HighlightCheck, highlights};
use super::{CameraLook, CameraTone, CameraTransform, HsvTable, Mat3, RawImage, Rgb32f, ToneMap, luminance_2020};

/// The look fitted to the file's camera JPEG, and whether that JPEG is black and white ([`monochrome`]).
/// `embedded`: the file's embedded lens correction, whose vignetting the render applies ([`look_proxies`]).
pub(crate) fn fit_preview(
    raw: &RawImage,
    bytes: &[u8],
    transform: &CameraTransform,
    lens: Option<&LensGeometry>,
    embedded: Option<&lightcraft_develop::EmbeddedLens>,
) -> (Option<CameraLook>, bool) {
    if !transform.matrix_is_fallback || !file_local_look(raw.format) {
        return (None, false);
    }
    let Some((sensor, reference, clipped)) = look_proxies(raw, bytes, transform, lens, embedded) else { return (None, false) };
    let black_and_white = monochrome(&reference);
    // A camera profile pooled from many photos knows colours this photo shows too little of;
    // try its colour first and fit tone/chroma per photo (picture styles vary).
    let profile = raw.metadata.model.as_deref().and_then(crate::camera_profiles::get);
    let colour = profile.as_ref().and_then(|p| Some((p.matrix().mul(&transform.matrix.inverse()?), p.hue_sat.clone())));
    // Sony's Dynamic Range Optimizer (on by default) brightens the camera JPEG's darker regions,
    // not the raw: keep the colour fitted to the JPEG, take the tone curve without DRO.
    let dro = lightcraft_raw::embedded_preview_dynamic_range_optimized(bytes) == Some(true);
    let pooled = profile.as_ref().and_then(|p| p.tone);
    let profile_matrix = colour.as_ref().map(|c| c.0);
    let fitted = fit_look_with(&sensor, &reference, &clipped, colour.clone(), dro);
    let tone_only = |colour| {
        let unclipped = without_clipped(&sensor, &clipped);
        let bright = HighlightCheck { pairs: highlights(&sensor, &reference), dro, grey: true };
        fit_tone_only_with(unclipped.as_ref().unwrap_or(&sensor), &reference, Some(colour), &bright)
    };
    let Some(look) = with_profile_colour(fitted, colour, pooled, tone_only) else { return (None, black_and_white) };
    let look = with_smooth_tone(look);
    // the camera's own curve past what this photo's JPEG showed
    let look = with_pooled_tone(look, profile_matrix, pooled);
    let look = if dro { with_dro_off_tone(look) } else { look };
    if lightcraft_pipeline::profiling() {
        eprintln!(
            "[profile] {:?} camera look: {:?}, {:?}, hue/sat table {}, camera profile available {}, DRO tone replaced {dro}",
            raw.format,
            look.matrix.0,
            look.tone,
            look.hue_sat.is_some(),
            profile.is_some()
        );
    }
    (Some(look), black_and_white)
}

/// `look` with its tone curve continued along the camera profile's `pooled` one ([`extend_tone`]), when the look
/// takes the profile's colour (`profile_matrix`). A look fitted with the photo's own matrix keeps its curve: the pooled
/// one maps luminance through the profile's matrix, which that photo's colours don't go through.
pub(super) fn with_pooled_tone(look: CameraLook, profile_matrix: Option<Mat3>, pooled: Option<CameraTone>) -> CameraLook {
    match (pooled, profile_matrix) {
        (Some(pooled), Some(matrix)) if look.matrix == matrix => CameraLook { tone: extend_tone(&look.tone, &pooled), ..look },
        _ => look,
    }
}

/// `fitted`, the photo's own look, or when no look fits it (a black-and-white JPEG has no colour; a dark one too few
/// colour pairs) its camera profile's `colour`: with the JPEG's tone curve when [`fit_tone_only`] finds one
/// (`monochrome_look` does it without a profile), else the profile's pooled tone curve, else the default raw one. Dropping the profile there for the
/// neutral fallback left a NIKON D780 frame 3.7 EV under, pushed back up, at 37% of its properly exposed twin's chroma
/// (88-99% with the profile's colour).
pub(super) fn with_profile_colour(
    fitted: Option<CameraLook>,
    colour: Option<(Mat3, Option<HsvTable>)>,
    pooled: Option<CameraTone>,
    tone_only: impl FnOnce((Mat3, Option<HsvTable>)) -> Option<CameraLook>,
) -> Option<CameraLook> {
    if fitted.is_some() {
        return fitted;
    }
    let colour = colour?;
    tone_only(colour.clone()).or_else(|| {
        Some(CameraLook { matrix: colour.0, tone: pooled.or_else(lightcraft_pipeline::tone::default_raw_camera_tone)?, hue_sat: colour.1 })
    })
}

/// Sensor level (normalised, white = 1) at or above which a raw channel counts as clipped, as in
/// the render's highlight reconstruction.
pub(super) const SENSOR_CLIP: f32 = 0.99;

/// [`fit_look_with`] for a photo without Sony's DRO.
#[cfg(test)]
pub(super) fn fit_look(sensor: &Rgb32f, reference: &Rgb32f, clipped: &[bool], colour: Option<(Mat3, Option<HsvTable>)>) -> Option<CameraLook> {
    fit_look_with(sensor, reference, clipped, colour, false)
}

/// The photo's look, refitted without the proxy pixels whose sensor values are clipped.
///
/// A clipped raw pixel no longer records the scene's colour: with one channel held at the clip
/// level while the others keep rising, a white overcast sky comes out magenta or blue through the
/// camera matrix, while the camera JPEG shows it white. As correspondences such pixels teach the
/// colour matrix to pull colours toward grey, and the chroma curve to remove colour at their
/// display luminance (on a Z 6II forest under a clipped sky the curve cut colourfulness above
/// display luminance 0.4 to 13–19%, and every one of its samples there was clipped). The render
/// rebuilds clipped highlights separately (`lightcraft_raw::highlight`), so the look is fitted on
/// what the sensor measured.
///
/// The search on all pixels decides, as before, whether the photo gets a look and which attempt
/// of [`search_ordered`] gives it; only that attempt is refitted without the clipped pixels, and
/// when the refit misses the acceptance gates the look on all pixels is kept. So no photo loses
/// its look and none switches attempt (a refit that just clears the gate on all pixels must not
/// replace a look fitted away from edges). A photo that had no look gets one when the search
/// without the clipped pixels finds it, and otherwise the [`fit_partial`] look when that is clearly
/// closer to the camera JPEG than the neutral fallback.
pub(super) fn fit_look_with(
    sensor: &Rgb32f,
    reference: &Rgb32f,
    clipped: &[bool],
    colour: Option<(Mat3, Option<HsvTable>)>,
    dro: bool,
) -> Option<CameraLook> {
    let unclipped = without_clipped(sensor, clipped);
    // from the proxies as they are: the retries' filters (clipped pixels, edges) don't remove them
    let bright = HighlightCheck { pairs: highlights(sensor, reference), dro, grey: false };
    let Some((look, attempt)) = search_ordered(sensor, reference, colour.clone(), TONE_FITS, &bright) else {
        return unclipped
            .as_ref()
            .and_then(|u| search_ordered(u, reference, colour, TONE_FITS, &bright))
            .map(|(look, _)| look)
            .or_else(|| fit_partial(unclipped.as_ref().unwrap_or(sensor), reference, &bright));
    };
    let Some(unclipped) = unclipped else { return Some(look) };
    let refit = fit_attempt(&unclipped, reference, &colour, attempt, &bright);
    if refit.is_none() && lightcraft_pipeline::profiling() {
        eprintln!("[profile] camera look: no fit without the clipped pixels on the accepted attempt, keeping the fit on all pixels");
    }
    Some(refit.unwrap_or(look))
}

/// `sensor` with its clipped pixels set to NaN (left out of every training pair), or `None` when
/// none is clipped.
pub(super) fn without_clipped(sensor: &Rgb32f, clipped: &[bool]) -> Option<Rgb32f> {
    if clipped.len() != sensor.data.len() || !clipped.iter().any(|c| *c) {
        return None;
    }
    let mut out = sensor.clone();
    for (p, c) in out.data.iter_mut().zip(clipped) {
        if *c {
            *p = [f32::NAN; 3];
        }
    }
    if lightcraft_pipeline::profiling() {
        eprintln!(
            "[profile] camera look: {} of {} proxy pixels have a clipped sensor channel",
            clipped.iter().filter(|c| **c).count(),
            clipped.len()
        );
    }
    Some(out)
}

/// 1 where any channel of a camera-RGB pixel is at or above [`SENSOR_CLIP`], else 0.
pub(super) fn clip_mask(camera: &Rgb32f) -> Rgb32f {
    let mut mask = camera.clone();
    mask.map_in_place(|p| if p.iter().any(|v| *v >= SENSOR_CLIP) { [1.0; 3] } else { [0.0; 3] });
    mask
}

/// Sony's global tone curve with the Dynamic Range Optimizer off (Standard creative style), pooled
/// from 12 CC0 raw.pixls.us ARWs of 10 interchangeable-lens bodies and their camera JPEGs; the file
/// lists them and how the curve was derived (`assets/ATTRIBUTION.md`). Pooled the same way from 55
/// private ILCE-7CR photos with DRO off, the curve differs by at most 1.2 L* between scene luminance
/// 0.01 and 0.5. Issue #244, `docs/camera-preview-colour.md`.
const SONY_DRO_OFF_TONE: &str = include_str!("../../../../assets/camera-tone/sony-dro-off.json");

/// [`SONY_DRO_OFF_TONE`]'s curve (`None` only if the built-in file were invalid; a test checks it).
pub(super) fn sony_dro_off_tone() -> Option<CameraTone> {
    #[derive(serde::Deserialize)]
    struct File {
        knots: [[f32; 2]; 32],
    }
    static TONE: std::sync::OnceLock<Option<CameraTone>> = std::sync::OnceLock::new();
    *TONE.get_or_init(|| serde_json::from_str::<File>(SONY_DRO_OFF_TONE).ok().and_then(|f| CameraTone::new(f.knots)))
}

/// `look`, fitted to a camera JPEG brightened by Sony's Dynamic Range Optimizer, with its tone
/// curve lowered to Sony's without DRO ([`SONY_DRO_OFF_TONE`]) wherever that is darker. DRO only
/// brightens, so the fitted curve bounds the curve without it from above, everywhere: where Sony's
/// curve is brighter than the photo's own (the 1″ compacts map raw values darker), the photo keeps
/// its own. Its colour (matrix, hue/saturation table and chroma curve) stays as fitted.
pub(super) fn with_dro_off_tone(look: CameraLook) -> CameraLook {
    CameraLook { tone: dro_off(&look.tone), ..look }
}

/// The curve of [`with_dro_off_tone`]: `own` lowered to Sony's without DRO wherever that is darker,
/// or `own` unchanged when it can't be.
///
/// The lower of the two curves is taken all along the fitted curve's range, not only at its knots,
/// with a smooth bend where they cross ([`TONE_SMOOTHING`]). Lowered only at the knots, a curve
/// whose last segment spans three stops jumped from Sony's curve to the fitted one at the
/// second-last knot, right at skin luminance in an ILCE-7CM2 portrait (issue #1369).
///
/// Past its last knot a curve goes on as a shoulder whose rate comes from its last two knots
/// (`CameraTone::apply`): lowering the second-last knot more than the last steepens it, and the
/// extended highlights would end up above the fitted curve, so [`ease_shoulder`] raises it (never
/// above the fitted curve) until the rate is at most the fitted curve's. Process V5's shoulder
/// (`CameraTone::apply_rolloff`) is not part of this bound or of `at_most`: V1 to V4 read the
/// same curve, and a V5 bound here would change their renders. It stays below the fitted
/// curve's too when the last segment's slope over the squared gap to white is at most the fitted
/// curve's; a lowered curve with a nearly flat last segment can end up above it far past the last
/// knot under V5 (issue #1632).
pub(super) fn dro_off(own_tone: &CameraTone) -> CameraTone {
    let Some(dro_off) = sony_dro_off_tone() else { return *own_tone };
    let own = own_tone.knots();
    let Some(grid) = LogGrid::over(own) else { return *own_tone };
    if grid.xs.iter().all(|&x| dro_off.apply(x) >= own_tone.apply(x)) {
        return *own_tone;
    }
    // How far the fitted curve lies below Sony's (log display luminance; 0 where it doesn't),
    // blurred so the lower curve bends smoothly where the two cross.
    let sony: Vec<f64> = grid.xs.iter().map(|&x| log_level(dro_off.apply(x))).collect();
    let below: Vec<f64> = grid.xs.iter().zip(&sony).map(|(&x, s)| (log_level(own_tone.apply(x)) - s).min(0.0)).collect();
    let curve: Vec<f64> = sony.iter().zip(blur_mirrored(&below, TONE_SMOOTHING / grid.step)).map(|(s, b)| s + b).collect();
    // never above the fitted curve
    let [.., [own_x, own_end]] = *own;
    let mut knots = grid.knots(&curve, own_end.min(dro_off.apply(own_x)), |x| own_tone.apply(x));
    ease_shoulder(&mut knots, own, |x| own_tone.apply(x));
    let Some(tone) = CameraTone::new(knots).and_then(|tone| tone.with_chroma(*own_tone.chroma())) else { return *own_tone };
    if !at_most(&tone, own_tone) {
        return *own_tone;
    }
    tone
}

/// `look` with its fitted tone curve smoothed: its log-log slope blurred over [`TONE_SMOOTHING`]
/// along log scene luminance, put back on knots spaced evenly in log scene luminance, both ends and
/// the shoulder past the last knot kept ([`ease_shoulder`]). Its colour stays as fitted.
///
/// The fitted knots follow the photo's pixels: a dark scene in front of a clipped screen puts most
/// of them in the shadows and leaves a few segments over the brighter stops, and quantile matching
/// against a JPEG the camera tone-mapped locally (Sony's DRO) bends the curve where no global
/// curve bends. A segment much flatter or steeper than its neighbours squeezes or stretches every
/// gradient across its range: skin and satin in ILCE-7CM2 portraits rendered as flat patches with
/// hard edges, as if posterized, where the camera JPEG is smooth (issue #1369). Steps between pixel
/// populations are bounded before this, in the fit ([`super::tone::limit_elasticity`]); averaging
/// slopes never makes a segment steeper than the steepest it averages.
pub(super) fn with_smooth_tone(look: CameraLook) -> CameraLook {
    let own = *look.tone.knots();
    let Some(grid) = LogGrid::over(&own) else { return look };
    let values: Vec<f64> = grid.xs.iter().map(|&x| log_level(look.tone.apply(x))).collect();
    let (Some(&first), Some(&last)) = (values.first(), values.last()) else { return look };
    let slope: Vec<f64> = values.windows(2).map(|w| (w[1] - w[0]) / grid.step).collect();
    let smooth = blur_mirrored(&slope, TONE_SMOOTHING / grid.step);
    // Integrated back, scaled so that both ends stay where the fitted curve has them.
    let total = smooth.iter().sum::<f64>() * grid.step;
    if !(total.is_finite() && total > 0.0 && last > first) {
        return look;
    }
    let mut curve = Vec::with_capacity(TONE_GRID);
    let mut y = first;
    curve.push(y);
    for s in &smooth {
        y += s * grid.step * (last - first) / total;
        curve.push(y);
    }
    let [.., [_, own_end]] = own;
    let mut knots = grid.knots(&curve, own_end, |_| 1.0);
    ease_shoulder(&mut knots, &own, |_| 1.0);
    match CameraTone::new(knots).and_then(|tone| tone.with_chroma(*look.tone.chroma())) {
        Some(tone) => CameraLook { tone, ..look },
        None => look,
    }
}

/// Natural log of a display level, floored so black stays finite.
fn log_level(y: f32) -> f64 {
    f64::from(y).max(1e-6).ln()
}

/// Points a fitted tone curve is evaluated at to smooth or lower it, evenly spaced in log scene
/// luminance: 33 between neighbouring knots of the result.
const TONE_GRID: usize = 31 * 33 + 1;

/// Width (standard deviation in natural log of scene luminance; 0.5 ≈ ⅔ stop) of the Gaussian a
/// fitted tone curve's log-log slope is blurred with ([`with_smooth_tone`]), and how far the fitted
/// curve lies below Sony's DRO-off one ([`dro_off`]). ⅔ stop made skin and satin in the
/// ILCE-7CM2 portraits as smooth as in their camera JPEGs.
const TONE_SMOOTHING: f64 = 0.5;

/// Width (standard deviation in natural log of scene luminance; 0.7 ≈ 1 stop) of the ramp that
/// eases a raise of the second-last knot ([`ease_shoulder`]) into the knots below it.
const SHOULDER_RAMP: f64 = 0.7;

/// [`TONE_GRID`] scene luminances from a curve's first knot to its last.
struct LogGrid {
    xs: Vec<f32>,
    /// Natural log of the ratio between neighbouring points.
    step: f64,
    ends: [f32; 2],
}

impl LogGrid {
    fn over(knots: &[[f32; 2]; 32]) -> Option<LogGrid> {
        let [[first, _], .., [last, _]] = *knots;
        let ends = [first, last];
        let (l0, l1) = (f64::from(first).ln(), f64::from(last).ln());
        let step = (l1 - l0) / (TONE_GRID - 1) as f64;
        if !(step.is_finite() && step > 0.0) {
            return None;
        }
        // the ends exactly at the knots: rounded through `exp`, the first point can land past the
        // first knot, on a segment that rises from black
        let xs = (0..TONE_GRID)
            .map(|i| match i {
                0 => first,
                i if i == TONE_GRID - 1 => last,
                i => (l0 + i as f64 * step).exp() as f32,
            })
            .collect();
        Some(LogGrid { xs, step, ends })
    }

    /// Knots on `curve` (log display luminance at each grid point), each at most `cap(x)`, the last
    /// at `end`; increasing, below white, both ends exactly at the grid's.
    fn knots(&self, curve: &[f64], end: f32, cap: impl Fn(f32) -> f32) -> [[f32; 2]; 32] {
        let mut knots = [[0.0_f32; 2]; 32];
        let mut previous = 0.0_f32;
        for (k, knot) in knots.iter_mut().enumerate() {
            let i = k * (TONE_GRID - 1) / 31;
            let x = self.xs.get(i).copied().unwrap_or(self.ends[1]);
            let y = if k == 31 { end } else { (curve.get(i).copied().unwrap_or(0.0).exp() as f32).min(cap(x)) };
            *knot = [x, y.max(previous).min(0.9999_f32.max(previous))];
            previous = knot[1];
        }
        let [[first, _], .., [last, _]] = &mut knots;
        (*first, *last) = (self.ends[0], self.ends[1]);
        knots
    }
}

/// Past its last knot a curve goes on as a shoulder whose rate comes from its last two knots
/// (`CameraTone::apply`): moving the second-last knot down steepens it, and the extended highlights
/// would end up brighter than `own`'s. Raises `knots`' second-last knot until the rate is at most
/// `own`'s, easing the raise into the knots below with a bell-shaped ramp ([`SHOULDER_RAMP`], about
/// a stop wide) so it doesn't bend the curve sharply either; no knot above `cap(x)`.
///
/// The bound is the one V1 to V4 read. With the last knot at or below `own`'s, it also keeps the
/// last segment's slope over its squared gap to white at most `own`'s, the bound under which V5's
/// shoulder (`CameraTone::apply_rolloff`) stays below `own`'s (issue #1632), except where `own`'s
/// last segment is flatter than the 0.1 the V1 to V4 shoulder floors its rate at.
fn ease_shoulder(knots: &mut [[f32; 2]; 32], own: &[[f32; 2]; 32], cap: impl Fn(f32) -> f32) {
    let [.., a, b] = *own;
    let [.., second_last, end] = *knots;
    let rate = ((b[1] - a[1]) / (b[0] - a[0])).clamp(0.1, 16.0) / (1.0 - b[1]).max(0.01);
    let floor = end[1] - rate * (1.0 - end[1]).max(0.01) * (end[0] - second_last[0]);
    let raised = second_last[1].max(floor).min(end[1]);
    let raise = f64::from(raised / second_last[1].max(1e-6)).ln();
    if raise.is_finite() && raise > 0.0 {
        let top = f64::from(second_last[0]).ln();
        // between the ends: the first knot stays where the curve starts
        for knot in knots.iter_mut().take(30).skip(1) {
            let d = (top - f64::from(knot[0]).ln()) / SHOULDER_RAMP;
            let lifted = knot[1] * (raise * (-0.5 * d * d).exp()).exp() as f32;
            knot[1] = lifted.min(cap(knot[0])).max(knot[1]);
        }
    }
    let [.., [_, second_last_y], _] = knots;
    *second_last_y = raised;
    let mut previous = 0.0_f32;
    for knot in knots.iter_mut() {
        knot[1] = knot[1].max(previous);
        previous = knot[1];
    }
}

/// `values` blurred with a Gaussian of standard deviation `sigma` (in samples), mirrored at both
/// ends so that a value running into an end stays as it is there.
fn blur_mirrored(values: &[f64], sigma: f64) -> Vec<f64> {
    let n = values.len();
    if n == 0 || !(sigma.is_finite() && sigma > 0.0) {
        return values.to_vec();
    }
    let radius = ((3.0 * sigma).ceil() as usize).min(n.saturating_sub(1));
    let kernel: Vec<f64> = (0..=radius).map(|k| (-0.5 * (k as f64 / sigma).powi(2)).exp()).collect();
    let at = |i: isize| {
        let n = n as isize;
        let j = if i < 0 {
            -i - 1
        } else if i >= n {
            2 * n - i - 1
        } else {
            i
        };
        values.get(j.clamp(0, n - 1) as usize).copied().unwrap_or(0.0)
    };
    (0..n as isize)
        .map(|i| {
            // the centre weight: `kernel` holds 0..=radius, so it is never empty
            let centre = kernel.first().copied().unwrap_or(1.0);
            let (mut sum, mut weight) = (centre * at(i), centre);
            for (k, w) in kernel.iter().enumerate().skip(1) {
                let k = k as isize;
                sum += w * (at(i - k) + at(i + k));
                weight += 2.0 * w;
            }
            sum / weight
        })
        .collect()
}

/// Whether curve `a` is nowhere brighter than `b` over the scene luminances the finish stage's tone
/// table covers ([`ToneMap::camera`]).
pub(super) fn at_most(a: &CameraTone, b: &CameraTone) -> bool {
    use lightcraft_pipeline::tone::{GREY, LUT_MAX_EV, LUT_MIN_EV, LUT_N};
    (0..LUT_N).all(|i| {
        let x = GREY * 2f32.powf(LUT_MIN_EV + (LUT_MAX_EV - LUT_MIN_EV) * i as f32 / (LUT_N - 1) as f32);
        a.apply(x) <= b.apply(x) + 1e-5
    })
}

/// Pixel cap for the embedded JPEG decoded for the fit. The codec checks it before decoding and
/// decodes at full size, so a 66.5 MP full-frame ILCE-7RM6 JPEG transiently needs ~200 MB (3 B/px);
/// 128 MP also admits 100 MP medium-format previews.
pub(super) const FIT_PREVIEW_MAX_PIXELS: u64 = 128_000_000;

/// A DNG's tone and chroma curves fitted to its own camera JPEG ([`dng_tone_eligible`]); the file's colour model
/// (matrix, profile tables, white balance) stays as it is: the proxy goes through the file's tables and the given
/// colour of the search is the identity. Same held-out acceptance gates as [`fit_look`]; the preview must not be a
/// thumbnail ([`MIN_PREVIEW_FRACTION`]), must show the same picture ([`structure_agrees`]), and the curve must not
/// clip more highlights than the plain render ([`clips_more`]).
pub(super) fn fit_dng_tone(
    raw: &RawImage,
    bytes: &[u8],
    transform: &CameraTransform,
    lens: Option<&lightcraft_develop::EmbeddedLens>,
) -> Option<CameraLook> {
    // Logged under LIGHTCRAFT_PROFILE so a corpus run can count the outcome per gate.
    let refuse = |why: &str| {
        if std::env::var_os("LIGHTCRAFT_PROFILE").is_some() {
            eprintln!("DNGTONE refused {why}");
        }
        None
    };
    let Some((mut sensor, reference, clipped)) = proxies(raw, bytes, transform, PROXY, MIN_PREVIEW_FRACTION, None, None) else {
        return refuse("preview");
    };
    // As the loader renders it: the profile's tables around the baseline exposure.
    let xy = lightcraft_raw::color::as_shot_white_xy(raw);
    if let Some(tables) = lightcraft_raw::profile::ProfileTables::new(&raw.color.profile, lightcraft_raw::color::illuminant_weight(&raw.color, xy)) {
        let gain = 2f32.powf(transform.baseline_exposure as f32);
        sensor.map_in_place(|p| tables.apply(p.map(|v| v / gain), gain));
    }
    if (sensor.width, sensor.height) != (reference.width, reference.height) {
        return refuse("preview");
    }
    // a lens database's correction in the share the camera JPEG shows, as for the other raws (`look_proxies`)
    match lens.filter(|l| l.source == lightcraft_develop::LensSource::Database).and_then(|l| l.vignette) {
        Some(vignette) => database_vignetting(&mut sensor, &reference, &clipped, &vignette, ProxyFrame::new(raw.orientation)),
        None => correct_vignetting(&mut sensor, lens, raw.orientation),
    }
    if !structure_agrees(&sensor, &reference) {
        return refuse("structure");
    }
    let unclipped = without_clipped(&sensor, &clipped);
    let fit_on = unclipped.as_ref().unwrap_or(&sensor);
    let colour = Some((Mat3::IDENTITY, None));
    let bright = HighlightCheck { pairs: highlights(&sensor, &reference), dro: false, grey: false };
    let look = TONE_FITS.iter().find_map(|&tone| {
        [false, true].into_iter().find_map(|away_from_edges| {
            fit_attempt(fit_on, &reference, &colour, Attempt { tone, profile: true, away_from_edges, dark: true }, &bright)
        })
    });
    let Some(look) = look else { return refuse("fit") };
    let plain = match raw.color.profile.tone_curve.as_ref().and_then(crate::files::dng_tone_curve) {
        Some(curve) => ToneMap::camera(&curve, 0.0, 0.0, 0.0),
        None => ToneMap::new(0.0, 0.0, 0.0),
    };
    let fitted = ToneMap::camera(&look.tone, 0.0, 0.0, 0.0);
    if clips_more(&sensor, &reference, &fitted, &plain) {
        return refuse("clip");
    }
    if std::env::var_os("LIGHTCRAFT_PROFILE").is_some() {
        eprintln!("DNGTONE accepted");
    }
    Some(look)
}

/// Whether the fitted tone map puts clearly more of the photo's proxy pixels at or near white than both the plain
/// render and the camera's own preview do ([`CLIP_TOLERANCE`]): a fit that clips what the camera clips too is the
/// camera's look, one that clips what neither does loses highlight detail.
pub(super) fn clips_more(sensor: &Rgb32f, reference: &Rgb32f, fitted: &ToneMap, plain: &ToneMap) -> bool {
    let near_white = |tone: &ToneMap| {
        let n = sensor.data.iter().filter(|p| p.iter().all(|v| v.is_finite()) && tone.apply(luminance_2020(p.map(|v| v.max(0.0)))) >= 0.98).count();
        n as f64 / sensor.data.len().max(1) as f64
    };
    let preview = reference.data.iter().filter(|p| luminance_2020(**p) >= 0.98).count() as f64 / reference.data.len().max(1) as f64;
    near_white(fitted) > near_white(plain).max(preview) + CLIP_TOLERANCE
}

/// The proxies a photo's look is fitted on ([`proxies`] at [`PROXY`]), the sensor's with the embedded vignetting
/// correction the render applies. Without it the tone curve learns the camera JPEG's corrected
/// brightness from the uncorrected sensor, and the render then corrects it again: 21 X-S10 RAFs rendered up to 0.3 EV
/// brighter in their midtones and 0.6 EV in their shadows than their camera JPEGs, about 0.05 EV once corrected.
pub(super) fn look_proxies(
    raw: &RawImage,
    bytes: &[u8],
    transform: &CameraTransform,
    lens: Option<&LensGeometry>,
    embedded: Option<&lightcraft_develop::EmbeddedLens>,
) -> Option<(Rgb32f, Rgb32f, Vec<bool>)> {
    proxies(raw, bytes, transform, PROXY, 0.0, lens, embedded)
}

/// Multiply `sensor` by the share of a lens database's `vignette` correction that the camera JPEG `reference` shows
/// ([`camera_vignetting_amount`]).
pub(super) fn database_vignetting(
    sensor: &mut Rgb32f,
    reference: &Rgb32f,
    clipped: &[bool],
    vignette: &lightcraft_develop::EmbeddedVignette,
    frame: ProxyFrame<'_>,
) {
    let amount = camera_vignetting_amount(sensor, reference, clipped, vignette, frame);
    apply_vignetting(sensor, vignette, frame, amount);
    if lightcraft_pipeline::profiling() {
        eprintln!("[profile] camera look: the camera JPEG shows {:.0} % of the lens database's vignetting correction", amount * 100.0);
    }
}

/// Where a sensor proxy's pixels sit in the oriented, cropped frame a lens's vignetting is in: `framing` (a CR3 proxy
/// moved to its camera JPEG's framing, [`super::proxy::framed_proxies`]) takes each pixel to the position it shows, and
/// `orientation` maps that position to the oriented frame.
#[derive(Clone, Copy, Debug)]
pub(super) struct ProxyFrame<'a> {
    pub(super) orientation: lightcraft_geom::Orientation,
    pub(super) framing: Option<Cr3Framing>,
    /// Accepted lens warp in the oriented CR3 crop, applied after the JPEG framing.
    pub(super) lens: Option<&'a lightcraft_develop::EmbeddedLens>,
}

impl ProxyFrame<'_> {
    /// A proxy whose pixels are where they were sampled, in the frame `orientation` maps to the oriented one.
    pub(super) fn new(orientation: lightcraft_geom::Orientation) -> Self {
        Self { orientation, framing: None, lens: None }
    }
}

/// Steps between none and all of a lens database's vignetting correction that [`camera_vignetting_amount`] tries.
const VIGNETTING_STEPS: u32 = 20;

/// Fewest usable proxy pixels [`camera_vignetting_amount`] measures on; with fewer it keeps the whole correction.
const MIN_VIGNETTING_PIXELS: usize = 256;

/// Hue sectors of the sensor's chromaticity that [`camera_vignetting_amount`] ranks within, besides the near-neutral
/// class ([`NEUTRAL_CHROMA`]).
const HUE_SECTORS: usize = 8;

/// Distance from grey (in `r - g`, `(r + g) / 2 - b` of the sensor's rgb chromaticity) below which a pixel counts as
/// near-neutral in [`camera_vignetting_amount`].
const NEUTRAL_CHROMA: f64 = 0.03;

/// Fewest pixels a chromaticity class needs to take part in [`camera_vignetting_amount`].
const MIN_CLASS_PIXELS: usize = 32;

/// Camera JPEG level at or above which a channel counts as clipped in [`camera_vignetting_amount`], as for the colour
/// pairs (`pairs::colour_pair`): the JPEG's brightness no longer follows the scene there, whether or not the sensor
/// clipped too ([`SENSOR_CLIP`]).
const JPEG_CLIP: f32 = 0.98;

/// The chromaticity class of a sensor pixel in [`camera_vignetting_amount`]: 0 near-neutral, else 1 + its hue sector.
fn chromaticity_class(p: [f64; 3]) -> usize {
    let p = p.map(|v| v.max(0.0));
    let sum = p[0] + p[1] + p[2];
    if sum.is_nan() || sum <= 0.0 {
        return 0;
    }
    let [r, g, b] = p.map(|v| v / sum);
    let (a, yb) = (r - g, (r + g) * 0.5 - b);
    if a.hypot(yb) < NEUTRAL_CHROMA {
        return 0;
    }
    let sector = ((yb.atan2(a) + std::f64::consts::PI) / std::f64::consts::TAU * HUE_SECTORS as f64) as usize;
    1 + sector.min(HUE_SECTORS - 1)
}

/// The share (0..=1, as the Vignetting amount slider scales it: `1 + (gain - 1) · amount`) of `vignette` that the
/// camera JPEG `reference` shows relative to the uncorrected `sensor` proxy. The camera's tone curve is monotone, so
/// with the share the camera applied, the corrected sensor orders its pixels by brightness as the JPEG does: the
/// share with the highest rank correlation of luminance. A camera's rendering also brightens or darkens some hues
/// more than others, and where those hues gather toward the corners (a blue sky above, a darker foreground), the
/// ranks across hues would read that as vignetting: the correlation is taken within classes of similar sensor
/// chromaticity ([`chromaticity_class`]), averaged by their pixel counts. Within a class the camera's rendering is
/// taken as alike: two saturations of one hue that it renders differently, one gathered toward the corners, can still
/// read as vignetting. Pixels clipped on the sensor (`clipped`) or in the JPEG ([`JPEG_CLIP`]), black and non-finite
/// pixels are left out. Proxies of different sizes, or fewer than
/// [`MIN_VIGNETTING_PIXELS`] usable pixels, keep the whole correction.
pub(super) fn camera_vignetting_amount(
    sensor: &Rgb32f,
    reference: &Rgb32f,
    clipped: &[bool],
    vignette: &lightcraft_develop::EmbeddedVignette,
    frame: ProxyFrame<'_>,
) -> f64 {
    vignetting_amount_from_gains(sensor, reference, clipped, vignetting_gains(sensor, vignette, frame))
}

/// Estimate the share shown by the JPEG, with each gain evaluated at the sensor position that supplied its pixel.
pub(super) fn vignetting_amount_from_gains(sensor: &Rgb32f, reference: &Rgb32f, clipped: &[bool], gains: impl IntoIterator<Item = f64>) -> f64 {
    if sensor.data.len() != reference.data.len() {
        return 1.0;
    }
    let usable = |p: &[f32; 3]| p.iter().all(|v| v.is_finite()) && luminance_2020(*p) > 0.0;
    let mut classes: Vec<Vec<(f64, [f64; 3], [f64; 3])>> = vec![Vec::new(); HUE_SECTORS + 1];
    for (i, ((s, r), g)) in sensor.data.iter().zip(&reference.data).zip(gains).enumerate() {
        if clipped.get(i).copied().unwrap_or(false) || !usable(s) || !usable(r) || r.iter().any(|v| *v >= JPEG_CLIP) {
            continue;
        }
        let s = s.map(f64::from);
        if let Some(class) = classes.get_mut(chromaticity_class(s)) {
            class.push((g, s, r.map(f64::from)));
        }
    }
    classes.retain(|c| c.len() >= MIN_CLASS_PIXELS);
    let total: usize = classes.iter().map(Vec::len).sum();
    if total < MIN_VIGNETTING_PIXELS {
        return 1.0;
    }
    let agreement = |amount: f64| {
        let weighted: f64 = classes
            .iter()
            .map(|class| {
                let pairs: Vec<([f64; 3], [f64; 3])> = class.iter().map(|(g, s, r)| (s.map(|v| v * (1.0 + (g - 1.0) * amount)), *r)).collect();
                super::pairs::rank_correlation_ties(&pairs) * class.len() as f64
            })
            .sum();
        weighted / total as f64
    };
    // ties keep the larger share, the correction a camera JPEG usually has (the file's own data always gets all of it)
    (0..=VIGNETTING_STEPS)
        .map(|s| f64::from(s) / f64::from(VIGNETTING_STEPS))
        .map(|a| (a, agreement(a)))
        .fold((1.0, f64::MIN), |best, (a, r)| if r > best.1 + 1e-9 || ((r - best.1).abs() <= 1e-9 && a > best.0) { (a, r) } else { best })
        .0
}

/// The render's vignetting gain (`optics::embedded_vignette_gain`) at each pixel of `sensor`, at the position `frame`
/// gives it in the oriented, cropped frame `vignette` is in.
pub(super) fn vignetting_gains(sensor: &Rgb32f, vignette: &lightcraft_develop::EmbeddedVignette, frame: ProxyFrame<'_>) -> Vec<f64> {
    let (w, h) = (sensor.width as f64, sensor.height as f64);
    let (ow, oh) = if frame.orientation.swaps_axes() { (h, w) } else { (w, h) };
    let width = sensor.width.max(1);
    let warp = frame.lens.map(|lens| super::proxy::profile_warp(lens, ow, oh));
    (0..sensor.data.len())
        .map(|i| {
            let (px, py) = ((i % width) as f64 + 0.5, (i / width) as f64 + 0.5);
            let (px, py) = match frame.framing {
                Some(framing) => {
                    let (x, y) = framing.source(px as f32, py as f32, sensor.width, sensor.height);
                    (f64::from(x), f64::from(y))
                }
                None => (px, py),
            };
            let (x, y) = frame.orientation.map(px, py, w, h);
            let point = lightcraft_geom::Point::new(x, y);
            let point = warp.as_ref().map_or(point, |warp| warp.corrected_to_source(point, 1));
            lightcraft_pipeline::optics::embedded_vignette_gain(vignette, point, ow, oh)
        })
        .collect()
}

/// Multiply `sensor` by `amount` of `vignette`'s correction, as the Vignetting amount slider scales it.
pub(super) fn apply_vignetting(sensor: &mut Rgb32f, vignette: &lightcraft_develop::EmbeddedVignette, frame: ProxyFrame<'_>, amount: f64) {
    let gains = vignetting_gains(sensor, vignette, frame);
    for (p, g) in sensor.data.iter_mut().zip(gains) {
        let gain = (1.0 + (g - 1.0) * amount) as f32;
        *p = p.map(|v| v * gain);
    }
}

/// Multiply the sensor proxy (sensor orientation, default crop) by the embedded vignetting correction, the gain the
/// pipeline applies to the render (`optics::embedded_vignette_gain`; `lens` is in the oriented, cropped frame): the
/// camera JPEG has it applied, so a tone fitted without it brightens the render's corners twice.
pub(super) fn correct_vignetting(sensor: &mut Rgb32f, lens: Option<&lightcraft_develop::EmbeddedLens>, orientation: lightcraft_geom::Orientation) {
    let Some(vignette) = lens.and_then(|l| l.vignette) else { return };
    apply_vignetting(sensor, &vignette, ProxyFrame::new(orientation), 1.0);
}
