use super::look_fit::{fit_dng_tone, fit_preview, look_proxies};
use super::mono::{Grey, fit_dark_tone, monochrome_look};
use super::pairs::FitPolicy;
use super::proxy::LensGeometry;
use super::tone::{ELASTICITY_BLACK, MAX_TONE_ELASTICITY, limit_elasticity};
use super::{CameraLook, CameraTone, CameraTransform, ColorData, D50, D65, Mat3, ProfileLook, REC2020, RawFormat, RawImage, ToneCurve, Xy, bradford};
use lightcraft_raw::profile::ToneCurveEval;

/// Long edge of the sensor/JPEG proxy a single photo's look is fitted on (the acceptance gates
/// below were set at this size).
pub(super) const PROXY: usize = 96;

/// Long edge of the proxies pooled for a camera profile: small objects (a shirt) get 4× the samples.
pub(crate) const PROFILE_PROXY: usize = 192;

/// Raw formats whose decoder supplies vendor white-balance multipliers but no camera colour matrix:
/// their starting look is fitted to the file's own JPEG, and white balance is relative to the
/// as-shot look (`docs/camera-preview-colour.md`). The catalog's `Photo::relative_wb` matches the
/// same formats by file extension.
pub(crate) fn file_local_look(format: RawFormat) -> bool {
    matches!(
        format,
        RawFormat::Arw
            | RawFormat::Nef
            | RawFormat::Nrw
            | RawFormat::Rw2
            | RawFormat::Raf
            | RawFormat::Cr3
            | RawFormat::Cr2
            | RawFormat::Pef
            | RawFormat::Srw
            | RawFormat::Orf
            | RawFormat::Crw
            | RawFormat::Mrw
            | RawFormat::Erf
    )
}

/// The colour a raw starts from, first available first: the file's own colour matrices (DNG); a look fitted to the
/// file's JPEG ([`fit_preview`]: with the camera profile for its model when there is one, else with colour fitted to
/// this photo alone); the model's colour matrices from measured spectral sensitivities (`lightcraft_raw::spectral`);
/// the neutral fallback. The spectral matrices only stand in for the neutral fallback, so a photo whose JPEG fit is
/// accepted renders as without them; when used they are written into `raw.color`. A photo whose JPEG is black and
/// white (a monochrome picture style) has no colour to fit, but still gives its tone curve: with the camera profile's
/// colour in [`fit_preview`], else on top of the spectral matrices or the fallback ([`monochrome_look`]). Returns the
/// as-shot white, the camera transform including any accepted JPEG matrix, and the fitted look.
/// `lens` is the file's own lens-correction warp ([`lens_geometry`], read before the caller removes it from
/// `OpcodeList3`): the camera applied it to its JPEG, so the sensor proxy is warped the same way before pairing.
/// `embedded` is the file's embedded lens correction: its vignetting is applied to the sensor proxy of every fit, as
/// the render applies it. Only tests call it: the app reaches the same fit through [`starting_colour_for_photo`] and
/// the DNG writers through [`starting_colour_tags_for`].
#[cfg(test)]
pub(crate) fn starting_colour(
    raw: &mut RawImage,
    bytes: &[u8],
    lens: Option<&LensGeometry>,
    embedded: Option<&lightcraft_develop::EmbeddedLens>,
) -> (Xy, CameraTransform, Option<CameraLook>) {
    let (xy, transform, look, _) = starting_colour_for(raw, bytes, lens, embedded, false, PhotoFit::STANDARD);
    (xy, transform, look)
}

/// [`starting_colour`] for a photo whose camera JPEG may show an infrared rendering, with a flag
/// for a DNG tone fit skipped because the JPEG may show embedded develop edits. `infrared_look`: the fit is for the
/// infrared camera look; `infrared_photo`: the photo is stored as an infrared one ([`crate::media::infrared_photo`]),
/// with or without that look, so it never takes a typical camera's colour, as its DNG export doesn't.
pub(crate) fn starting_colour_for_photo(
    raw: &mut RawImage,
    bytes: &[u8],
    lens: Option<&LensGeometry>,
    embedded: Option<&lightcraft_develop::EmbeddedLens>,
    infrared_look: bool,
    infrared_photo: bool,
) -> (Xy, CameraTransform, Option<CameraLook>, bool) {
    let policy = if infrared_look { FitPolicy::InfraredPhoto } else { FitPolicy::StandardPhoto };
    starting_colour_for(raw, bytes, lens, embedded, false, PhotoFit { policy, infrared: infrared_look || infrared_photo })
}

/// [`starting_colour`] with the file's baseline exposure left on the fit. For a caller that takes only the look's
/// tone and puts it in a render that keeps that baseline: an imported camera profile without a tone curve keeps the
/// tone of the look fitted to the camera JPEG (`files::load`), and its render (`DcpProfile::applied_to`)
/// still carries the file's baseline, so the tone must be fitted on the sensor with it. `infrared`: the photo is an
/// infrared one, so a black-and-white JPEG's tone is fitted on the colour it had, never a typical camera's (the fit
/// itself is a standard one, as for every photo developed with an imported profile).
pub(crate) fn starting_colour_at_file_gain(
    raw: &mut RawImage,
    bytes: &[u8],
    lens: Option<&LensGeometry>,
    embedded: Option<&lightcraft_develop::EmbeddedLens>,
    infrared: bool,
) -> (Xy, CameraTransform, Option<CameraLook>) {
    let (xy, transform, look, _) = starting_colour_for(raw, bytes, lens, embedded, true, PhotoFit { infrared, ..PhotoFit::STANDARD });
    (xy, transform, look)
}

fn starting_colour_for(
    raw: &mut RawImage,
    bytes: &[u8],
    lens: Option<&LensGeometry>,
    embedded: Option<&lightcraft_develop::EmbeddedLens>,
    keep_baseline: bool,
    photo: PhotoFit,
) -> (Xy, CameraTransform, Option<CameraLook>, bool) {
    starting_colour_for_with(raw, bytes, lens, embedded, keep_baseline, photo, fit_dng_tone)
}

/// How a photo's starting colour is fitted: the camera JPEG fit's `policy`, and apart from it whether the photo is an
/// infrared one, which never takes a typical camera's colour ([`starting_colour_at`]). A tone kept under an imported
/// camera profile is fitted as a standard photo's, infrared or not ([`starting_colour_at_file_gain`]).
#[derive(Clone, Copy)]
pub(super) struct PhotoFit {
    pub policy: FitPolicy,
    pub infrared: bool,
}

impl PhotoFit {
    pub const STANDARD: PhotoFit = PhotoFit { policy: FitPolicy::StandardPhoto, infrared: false };
}

/// [`starting_colour_for`] with the DNG tone fit passed in (tests pin the DNG branch with it).
pub(super) fn starting_colour_for_with(
    raw: &mut RawImage,
    bytes: &[u8],
    lens: Option<&LensGeometry>,
    embedded: Option<&lightcraft_develop::EmbeddedLens>,
    keep_baseline: bool,
    PhotoFit { policy, infrared }: PhotoFit,
    fit_dng: impl FnOnce(&RawImage, &[u8], &CameraTransform, Option<&lightcraft_develop::EmbeddedLens>) -> Option<CameraLook>,
) -> (Xy, CameraTransform, Option<CameraLook>, bool) {
    let (xy, t, look) = starting_colour_at(
        keep_baseline,
        infrared,
        raw,
        |raw, t| fit_preview(raw, bytes, t, lens, embedded, policy),
        |raw, t| monochrome_look(raw, bytes, t, lens, embedded),
        |raw, t| {
            if !file_local_look(raw.format) {
                return None;
            }
            let (sensor, reference, clipped, _) = look_proxies(raw, bytes, t, lens, embedded)?;
            fit_dark_tone(&sensor, &reference, &clipped)
        },
    );
    if look.is_none() && dng_tone_eligible(raw, &t) {
        let look = fit_dng(raw, bytes, &t, embedded);
        // A preview too small or too different to fit teaches no look, so there is nothing to discard
        // or to count twice. One that fits but may show the embedded edits is not used: a raw converter's.
        // Saving settings into a DNG leaves a camera's own JPEG as it was.
        if look.is_some()
            && lightcraft_raw::dng_preview_names_application(bytes)
            && lightcraft_meta::embedded(bytes)
                .xmp
                .and_then(|packet| lightcraft_meta::parse_xmp(&packet).ok())
                .is_some_and(|xmp| crate::crs::has_preview_adjustments(&xmp.properties, &xmp.values))
        {
            return (xy, t, None, true);
        }
        return (xy, t, look.map(smoothed_look), false);
    }
    (xy, t, look, false)
}

/// Whether the profile's tone curve is absent or the identity (within 0.005 over the range).
fn identity_tone_curve(curve: Option<&lightcraft_raw::profile::ToneCurve>) -> bool {
    curve.is_none_or(|c| {
        (0..=32).all(|i| {
            let x = i as f32 / 32.0;
            (c.eval(x) - x).abs() < 0.005
        })
    })
}

/// A DNG with its own colour model whose tone is not (yet) defined by the file: a matrix, no
/// non-identity `ProfileToneCurve` and no `ProfileGainTableMap`. A `LookTable` does not define the tone: an
/// Adobe Standard profile carries one without a tone curve and is rendered with Lightroom's default curve on
/// top (Lightroom Classic's lossy DNGs rendered flat and dull without a fit), and the fit applies the tables
/// to its proxy, so it fits only the tone around them.
pub(crate) fn dng_tone_eligible(raw: &RawImage, t: &CameraTransform) -> bool {
    let p = &raw.color.profile;
    raw.format == RawFormat::Dng && !t.matrix_is_fallback && identity_tone_curve(p.tone_curve.as_ref()) && p.gain_table_map.is_none()
}

/// [`starting_colour`] with the JPEG fit (the look, and whether the JPEG is black and white) and the black-and-white
/// JPEG's tone fit and the near-black tone fallback passed in (tests pin the order with them).
#[cfg(test)]
pub(super) fn starting_colour_with<G: Into<Grey>>(
    raw: &mut RawImage,
    fit: impl FnOnce(&RawImage, &CameraTransform) -> (Option<CameraLook>, G),
    monochrome: impl FnOnce(&RawImage, &CameraTransform) -> Option<CameraLook>,
    dark: impl FnOnce(&RawImage, &CameraTransform) -> Option<CameraLook>,
) -> (Xy, CameraTransform, Option<CameraLook>) {
    starting_colour_at(false, false, raw, fit, monochrome, dark)
}

/// [`starting_colour_with`]; `keep_baseline` leaves the file's baseline exposure on the fit, for a render that keeps it
/// ([`starting_colour_at_file_gain`]); `infrared`: the photo is an infrared one, which never takes a typical camera's
/// colour.
pub(super) fn starting_colour_at<G: Into<Grey>>(
    keep_baseline: bool,
    infrared: bool,
    raw: &mut RawImage,
    fit: impl FnOnce(&RawImage, &CameraTransform) -> (Option<CameraLook>, G),
    monochrome: impl FnOnce(&RawImage, &CameraTransform) -> Option<CameraLook>,
    dark: impl FnOnce(&RawImage, &CameraTransform) -> Option<CameraLook>,
) -> (Xy, CameraTransform, Option<CameraLook>) {
    let start = |raw: &RawImage| {
        let xy = lightcraft_raw::color::as_shot_white_xy(raw);
        (xy, lightcraft_raw::color::camera_transform(raw, xy))
    };
    let (xy, t) = start(raw);
    if !t.matrix_is_fallback {
        return (xy, t, None);
    }
    // A look fitted to the camera's JPEG maps the sensor straight to what the camera shows, brightness included,
    // so a baseline exposure on top only scales the fit's input. The fit learns the same look, but the fixed
    // sensor range its pairs are drawn from (`pairs::collect_pairs`) then ends at that much less of the sensor's
    // range, and the brightest unclipped pixels drop out. A Fujifilm RAF's baseline is the camera's dynamic-range
    // exposure reduction (+0.72 EV on an X-T50): the chroma curve then saw few of the bright sky pixels that the
    // camera turns white, and the render left the sky blue. The fit and its render use unit gain; a photo with
    // no fitted look keeps the baseline. (Only a render that keeps the baseline itself, with the look's tone
    // under an imported camera profile, asks for the fit to keep it too.)
    let fitted_at = if keep_baseline { t } else { CameraTransform { baseline_exposure: 0.0, ..t } };
    let (look, grey) = fit(raw, &fitted_at);
    let Grey { black_and_white, nearly_black } = grey.into();
    if let Some(look) = look {
        let t = CameraTransform { matrix: look.matrix.mul(&fitted_at.matrix), ..fitted_at };
        let look = CameraLook { matrix: Mat3::IDENTITY, ..look };
        return (xy, t, Some(smoothed_look(look)));
    }
    let measured = measured_camera(raw);
    // A black-and-white JPEG teaches no colour (issue #2307): a model without measured matrices takes a typical
    // camera's, about as saturated as its photos shot in colour, where the neutral fallback showed about half the chroma.
    // Only when the file names its white: otherwise the typical camera's own D65 neutral would balance it, a cast on
    // this sensor (and on one that records no colour). An infrared photo's false colour stays as it was. A JPEG with too
    // few lit pixels is too dark to show whether it was shot in colour: a dark or pushed colour frame keeps the
    // fallback, as every colour JPEG that gives no look does; a low-key black-and-white frame with lit grey areas
    // does not. Samples that already carry the camera's white balance (three channels with unit multipliers: Sony's M
    // and S size ARWs, Canon's sRAW and mRAW, Nikon's small NEFs) have no white of their own to read through the typical
    // camera's matrices: they keep the fallback, and their As Shot with it.
    let typical = black_and_white && !nearly_black && !infrared && typical_camera_reads_white(raw);
    let camera = measured.or_else(|| if typical { lightcraft_raw::spectral::typical() } else { None });
    let (xy, t) = match camera {
        Some(camera) => {
            camera.fill(&mut raw.color);
            if lightcraft_pipeline::profiling() {
                if measured.is_some() {
                    eprintln!("[profile] {:?} camera colour from spectral sensitivities: {} {}", raw.format, camera.make, camera.model);
                } else {
                    eprintln!("[profile] {:?} camera colour: the mean of the spectral table's matrices (black-and-white JPEG)", raw.format);
                }
            }
            start(raw)
        }
        None => (xy, t),
    };
    // A black-and-white JPEG first tries its existing tone fit on the chosen colour.
    let look = if black_and_white { monochrome(raw, &t) } else { None };
    (xy, t, look.or_else(|| dark(raw, &t)).map(smoothed_look))
}

/// Resolve the file or database correction before the pooled and DNG colour fits remove lens opcodes.
pub(crate) fn correspondence_correction(raw: &RawImage, bytes: &[u8]) -> Option<lightcraft_develop::EmbeddedLens> {
    crate::lens_profiles::for_raw(&raw.info(), || lightcraft_meta::extract(bytes))
}

/// `look.tone` held to the same segment elasticity the fits use ([`limit_elasticity`]) and free of narrow
/// elasticity spikes ([`flatten_spikes`]), chroma kept: a curve below that bound with no spike (a look assembled
/// elsewhere, a pooled curve, a synthetic one) passes unchanged. With no pairs to weigh a window that reaches either end against leaving that end free, the pinned
/// window is kept; when that window cannot bring a segment under the bound, the segment is spread over a wider
/// window between its unchanged ends ([`spread_steep_segments`]) instead of reaching the render as a step.
fn smoothed_tone(tone: &CameraTone) -> CameraTone {
    let smoothed = limit_elasticity(*tone.knots(), &[]).and_then(CameraTone::new).and_then(|t| t.with_chroma(*tone.chroma())).unwrap_or(*tone);
    let steep = smoothed.knots().windows(2).any(|w| {
        let du = f64::from(w[1][0]).ln() - f64::from(w[0][0]).ln();
        du > 0.0 && (f64::from(w[1][1]) + ELASTICITY_BLACK).ln() - (f64::from(w[0][1]) + ELASTICITY_BLACK).ln() > MAX_TONE_ELASTICITY * du
    });
    let bounded = if steep {
        CameraTone::new(spread_steep_segments(*smoothed.knots())).and_then(|t| t.with_chroma(*tone.chroma())).unwrap_or(smoothed)
    } else {
        smoothed
    };
    CameraTone::new(flatten_spikes(*bounded.knots())).and_then(|t| t.with_chroma(*tone.chroma())).unwrap_or(bounded)
}

/// How far the average elasticity of a narrow band of segments may rise above that of the segment on each side of it
/// before the band counts as a spike. A fitted band can be well under [`MAX_TONE_ELASTICITY`] and still be a narrow
/// steep stretch between flat ones (issue #5186: a linear slope of 5.8 over 0.020 to 0.031, an elasticity of about
/// 2.2, flanked by segments under 1): it amplifies the noise of the tones in the band and compresses those next to
/// it, so a smooth gradient splits into two levels.
const MAX_SPIKE_ELASTICITY: f64 = 1.0;
/// How many times the larger neighbouring elasticity a spike's must be as well. An ordinary fitted curve has steeper
/// and flatter stretches (the steepest segment of the median fitted look is 2.1, of the 95th percentile 3.6, with
/// neighbours not far below it): a rise by less than this factor is that shape, not a band standing out from flat tones.
/// 3.0 beside 1.8 is left as it is, 2.2 beside 0.9 is not.
const MIN_SPIKE_RATIO: f64 = 2.0;
/// Widest a spike may be, in natural-log input (one stop), whether it is one segment or several. The knots of a
/// quantile fit bunch where the image has content, so a narrow band can hold several; a wider rise, a single wide
/// segment included, is the curve's own shape (an ordinary toe or shoulder) and is left as it is.
const MAX_SPIKE_WIDTH: f64 = std::f64::consts::LN_2;

/// `knots` with each elasticity spike spread: a run of one or more segments no wider than [`MAX_SPIKE_WIDTH`], whose
/// end-to-end elasticity is more than [`MAX_SPIKE_ELASTICITY`] above, and [`MIN_SPIKE_RATIO`] times, that of the segment
/// before it and of the one after it. The knots of the run move onto the straight log-log line between the unchanged outer ends of the run and its two
/// neighbouring segments, so the band's slope is spread over them and monotonicity is kept. Knots away from a spike do
/// not move, and a curve without one is returned as it is.
fn flatten_spikes(knots: [[f32; 2]; 32]) -> [[f32; 2]; 32] {
    let u: [f64; 32] = std::array::from_fn(|i| f64::from(knots[i][0]).ln());
    let mut v: [f64; 32] = std::array::from_fn(|i| (f64::from(knots[i][1]) + ELASTICITY_BLACK).ln());
    if u.iter().chain(v.iter()).any(|x| !x.is_finite()) || u.windows(2).any(|w| w[1] <= w[0]) {
        return knots;
    }
    let mut moved = [false; 32];
    for _ in 0..64 {
        let slope = |a: usize, b: usize| (v[b] - v[a]) / (u[b] - u[a]);
        // the run of segments from knot a to knot b, between the segment before it and the one after it
        let spike = (1..30)
            .flat_map(|a| (a + 1..31).map(move |b| (a, b)))
            .filter(|&(a, b)| u[b] - u[a] <= MAX_SPIKE_WIDTH)
            .map(|(a, b)| (a, b, slope(a, b), slope(a - 1, a).max(slope(b, b + 1))))
            .filter(|&(_, _, run, flank)| run - flank > MAX_SPIKE_ELASTICITY && run > MIN_SPIKE_RATIO * flank)
            .max_by(|x, y| (x.2 - x.3).total_cmp(&(y.2 - y.3)));
        let Some((a, b, _, _)) = spike else { break };
        let (lo, hi) = (a - 1, b + 1);
        for k in a..=b {
            v[k] = v[lo] + (v[hi] - v[lo]) * (u[k] - u[lo]) / (u[hi] - u[lo]);
            moved[k] = true;
        }
    }
    let mut out = knots;
    let mut previous = 0.0f32;
    for i in 0..32 {
        if moved[i] {
            out[i][1] = ((v[i].exp() - ELASTICITY_BLACK) as f32).max(previous).max(0.0);
        }
        previous = out[i][1];
    }
    out
}

/// Spread each segment still steeper than [`MAX_TONE_ELASTICITY`] over a window widened until its average
/// elasticity is under the bound, redistributing the window's log outputs evenly in log input between its
/// unchanged ends. Monotonicity is kept: a window's ends do not move and its outputs rise between them.
fn spread_steep_segments(knots: [[f32; 2]; 32]) -> [[f32; 2]; 32] {
    let u: [f64; 32] = std::array::from_fn(|i| f64::from(knots[i][0]).ln());
    let mut v: [f64; 32] = std::array::from_fn(|i| (f64::from(knots[i][1]) + ELASTICITY_BLACK).ln());
    if u.iter().chain(v.iter()).any(|x| !x.is_finite()) {
        return knots;
    }
    for _ in 0..32 {
        let mut worst = None;
        let mut worst_elasticity = MAX_TONE_ELASTICITY;
        for i in 0..31 {
            let du = u[i + 1] - u[i];
            if du <= 0.0 {
                continue;
            }
            let elasticity = (v[i + 1] - v[i]) / du;
            if elasticity > worst_elasticity {
                worst_elasticity = elasticity;
                worst = Some(i);
            }
        }
        let Some(i) = worst else { break };
        let (mut lo, mut hi) = (i, i + 1);
        while (v[hi] - v[lo]) / (u[hi] - u[lo]) > MAX_TONE_ELASTICITY && (lo > 0 || hi < 31) {
            if lo > 0 {
                lo = lo.saturating_sub(1);
            }
            if hi < 31 && (v[hi] - v[lo]) / (u[hi] - u[lo]) > MAX_TONE_ELASTICITY {
                hi += 1;
            }
        }
        let (ulo, uhi, vlo, vhi) = (u[lo], u[hi], v[lo], v[hi]);
        if uhi <= ulo {
            break;
        }
        for k in lo..=hi {
            v[k] = vlo + (vhi - vlo) * (u[k] - ulo) / (uhi - ulo);
        }
    }
    let mut out = knots;
    let mut previous = 0.0f32;
    for i in 0..32 {
        let y = ((v[i].exp() - ELASTICITY_BLACK) as f32).max(previous).max(0.0);
        out[i][1] = y;
        previous = y;
    }
    out
}

/// `look` with [`smoothed_tone`] as its tone curve.
fn smoothed_look(mut look: CameraLook) -> CameraLook {
    look.tone = smoothed_tone(&look.tone);
    look
}

/// The spectral table's matrices for `raw`'s model, when it has some: they come before any other colour.
fn measured_camera(raw: &RawImage) -> Option<&'static lightcraft_raw::spectral::Camera> {
    raw.metadata.model.as_deref().and_then(|model| lightcraft_raw::spectral::find(raw.metadata.make.as_deref(), model))
}

/// The file's part of the rule for a typical camera ([`starting_colour_at`]): the file names its white and its samples
/// don't carry it already. The camera JPEG decides the rest.
fn typical_camera_reads_white(raw: &RawImage) -> bool {
    !lightcraft_raw::samples_carry_white_balance(raw) && lightcraft_raw::spectral::names_as_shot_white(&raw.color, raw.wb_multipliers)
}

/// Whether [`starting_colour_tags_for`] of `raw` may differ with `neutral`: everything the file decides lets a typical
/// camera stand in (no colour matrices, none measured for the model, a white of its own). Only its camera JPEG can
/// then still rule one out; for any other file both give the same tags.
pub(crate) fn neutral_may_change_dng_colour(raw: &RawImage) -> bool {
    !lightcraft_raw::color::has_matrix(&raw.color) && measured_camera(raw).is_none() && typical_camera_reads_white(raw)
}

/// The colour a raw starts from ([`starting_colour`]) as DNG colour tags, for a DNG of the raw's camera RGB (Photo
/// Merge, issue #965): without them a merge of CR2s, whose colour comes from a look fitted to their JPEG, rendered
/// green and dark. `None` when the file has colour matrices of its own (a DNG keeps them).
pub(crate) fn starting_colour_tags(raw: &mut RawImage, bytes: &[u8]) -> Option<ColorData> {
    starting_colour_tags_for(raw, bytes, false)
}

/// [`starting_colour_tags`]; `neutral`: a black-and-white JPEG never brings a typical camera's colour, as for an
/// infrared photo ([`starting_colour_at`]) and as every conversion did before issue #2307.
pub(crate) fn starting_colour_tags_for(raw: &mut RawImage, bytes: &[u8], neutral: bool) -> Option<ColorData> {
    if lightcraft_raw::color::has_matrix(&raw.color) {
        return None;
    }
    let correction = correspondence_correction(raw, bytes);
    starting_colour_tags_at(raw, bytes, correction.as_ref(), neutral)
}

/// [`starting_colour_tags_at`] of a photo that is no infrared one, with the correction given (tests pin it).
#[cfg(test)]
pub(super) fn starting_colour_tags_with_correction(
    raw: &mut RawImage,
    bytes: &[u8],
    correction: Option<&lightcraft_develop::EmbeddedLens>,
) -> Option<ColorData> {
    starting_colour_tags_at(raw, bytes, correction, false)
}

/// Fit DNG colour in the stored sample space. Only a vignette owned by the file's
/// retained opcodes may enter the fit; external profile geometry still aligns the pairs.
fn starting_colour_tags_at(
    raw: &mut RawImage,
    bytes: &[u8],
    correction: Option<&lightcraft_develop::EmbeddedLens>,
    neutral: bool,
) -> Option<ColorData> {
    let correction = correction.map(|correction| lightcraft_develop::EmbeddedLens {
        vignette: crate::files::embedded_lens(&raw.info()).and_then(|lens| lens.vignette),
        ..*correction
    });
    // the white the source shows, decided before `starting_colour` may fill in measured matrices
    let scale = crate::files::WbScaleOf::new(raw.format, &raw.color, raw.wb_multipliers, &raw.metadata);
    let white = scale.dng_white(&raw.color, lightcraft_raw::color::as_shot_white_xy(raw));
    // Resolve the file warp before removing lens opcodes, just as opening the RAW does.
    // The fit needs uncorrected sensor samples; the caller still owns the original opcodes.
    let lens = super::lens_geometry(&raw.opcodes.list3);
    let list3 = std::mem::take(&mut raw.opcodes.list3);
    raw.opcodes.list3 = list3.iter().filter(|op| !op.is_lens_correction()).cloned().collect();
    let photo = PhotoFit { infrared: neutral, ..PhotoFit::STANDARD };
    let (_, t, look, _) = starting_colour_for(raw, bytes, lens.as_ref(), correction.as_ref(), false, photo);
    raw.opcodes.list3 = list3;
    dng_colour(&raw.color, &white, &t, look.as_ref())
}

/// Give a raw about to be written as a DNG of its own (Export as DNG, Convert / Copy as DNG) the colour it opens
/// with, when the file has no colour matrices (issue #1745: a Z 9 NEF's DNG had no `ColorMatrix1`, and other raw
/// converters refused it). The lens corrections stay in the DNG; only the fit sees the raw without them, as when
/// the photo opens. A photo that is not infrared ([`with_starting_colour_for`] with `neutral` false).
#[cfg(test)]
pub(crate) fn with_starting_colour(raw: &mut RawImage, bytes: &[u8]) {
    with_starting_colour_for(raw, bytes, false);
}

/// Give a raw about to be written as a DNG of its own (Export as DNG, Convert / Copy as DNG) the colour it opens
/// with, when the file has no colour matrices (issue #1745: a Z 9 NEF's DNG had no `ColorMatrix1`, and other raw
/// converters refused it). The lens corrections stay in the DNG; only the fit sees the raw without them, as when
/// the photo opens. `neutral` as in [`starting_colour_tags_for`]: for a photo with a stored infrared choice (under an
/// imported camera profile too), and for checking a DNG converted before typical camera colour existed.
pub(crate) fn with_starting_colour_for(raw: &mut RawImage, bytes: &[u8], neutral: bool) {
    if lightcraft_raw::color::has_matrix(&raw.color) {
        return;
    }
    let tags = starting_colour_tags_for(raw, bytes, neutral);
    if let Some(tags) = tags {
        raw.color = tags;
    }
}

/// DNG tags that render white-balanced camera RGB at its as-shot white as `t` with `look` on top does: one forward
/// matrix (with a colour matrix and as-shot neutral that agree with it at that white), the look's hue/saturation
/// table as `ProfileHueSatMap` and its tone curve as `ProfileToneCurve`. Not quite the same render: a DNG table
/// doesn't keep each pixel's luminance as the fitted one does ([`HueSat`]), and the chroma curve has no tag; on two
/// CC0 CR2s (EOS 550D, 40D) an HDR merge of three copies renders within mean CIE76 ΔE 1.07 and 0.47 of the photo
/// (1.47 and 0.66 without the table; 26 and 23 with no colour tags at all).
/// The colour matrices declare `declared`, the white balance the source shows ([`crate::files::WbScaleOf::dng_white`]),
/// so the DNG opens at the source's As Shot temperature and tint and a white-balance edit starts from it. Matrices
/// derived from `forward` put the declared white wherever the look and the generic camera model took it: ARW merges
/// opened at about 7000 K / +115 where the ARWs show 4800 K / +8, and any white-balance edit turned them green.
/// `forward` is used only with the as-shot neutral, so the render at As Shot doesn't depend on them.
/// `None` when the white balance or the matrix can't give tags.
pub(crate) fn dng_colour(tags: &ColorData, declared: &crate::files::DngWhite, t: &CameraTransform, look: Option<&CameraLook>) -> Option<ColorData> {
    let m = look.filter(|l| l.matrix != Mat3::IDENTITY).map_or(t.matrix, |l| l.matrix.mul(&t.matrix));
    // the DNG model renders the camera's white at unit brightness: what a look does to white's brightness goes
    // into the baseline exposure
    let white = m.apply([1.0; 3]);
    let k = (white[0] + white[1] + white[2]) / 3.0;
    if !(k.is_finite() && k > 1e-6 && t.wb.iter().all(|w| w.is_finite() && *w > 0.0)) {
        return None;
    }
    let m = Mat3(m.0.map(|r| r.map(|v| v / k)));
    let forward = bradford(D65, D50).mul(&REC2020.to_xyz()).mul(&m);
    let wb = t.wb.map(f64::from);
    let neutral = wb.map(|w| wb.iter().cloned().fold(f64::MAX, f64::min) / w);
    let (illuminant, color_matrix, analog_balance) = match declared {
        crate::files::DngWhite::Matrices(c) if lightcraft_raw::color::has_matrix(c) => (c.illuminant, c.color_matrix, c.analog_balance),
        crate::files::DngWhite::Matrices(_) => ([21, 0], [Some(declaring(t.white_xy, neutral)?), None], None),
        crate::files::DngWhite::At(xy) => ([21, 0], [Some(declaring(*xy, neutral)?), None], None),
    };
    if !color_matrix.iter().flatten().all(|m| m.0.iter().flatten().all(|v| v.is_finite())) {
        return None;
    }
    Some(ColorData {
        illuminant,
        color_matrix,
        // a second colour matrix comes with a second forward matrix (DNG spec): the same one, fitted at one white
        forward_matrix: [Some(forward), color_matrix[1].map(|_| forward)],
        camera_calibration: [None, None],
        analog_balance,
        as_shot_neutral: Some(neutral),
        as_shot_white_xy: None,
        baseline_exposure: t.baseline_exposure + k.log2(),
        baseline_sharpness: tags.baseline_sharpness,
        kelvin_presets: None,
        balanced_with: None,
        // the as-shot neutral above is the source's white: estimated if the source's was
        wb_estimated: tags.wb_estimated,
        profile: ProfileLook {
            hue_sat_map: [look.and_then(|l| l.hue_sat.clone()), None],
            tone_curve: look.and_then(|l| dng_tone_curve(&l.tone)),
            ..Default::default()
        },
    })
}

/// An XYZ → camera colour matrix under which camera `neutral` is white `xy`: the generic camera model, scaled per
/// channel. `None` when the model gives no positive neutral there.
fn declaring(xy: Xy, neutral: [f64; 3]) -> Option<Mat3> {
    let g = lightcraft_raw::color::xyz_to_camera(&ColorData::default(), xy);
    let n = g.apply(xy.to_xyz());
    if !n.iter().all(|v| v.is_finite() && *v > 1e-9) {
        return None;
    }
    Some(Mat3::diag(neutral[0] / n[0], neutral[1] / n[1], neutral[2] / n[2]).mul(&g))
}

/// A camera tone curve as a DNG `ProfileToneCurve` (linear in, linear out, 1 = white): sampled densely over the
/// 12 stops below white, the range the curve is read back over (`files::dng_tone_curve`). The look's tone is already
/// the smoothed one ([`smoothed_tone`], in [`starting_colour_at`]), so the tags carry the curve the render uses.
fn dng_tone_curve(tone: &CameraTone) -> Option<ToneCurve> {
    const N: usize = 256;
    let samples = (0..=N).map(|i| {
        let x = 2f32.powf(-12.0 + 12.0 * i as f32 / N as f32);
        [x, tone.apply(x).min(1.0)]
    });
    let flat: Vec<f64> = std::iter::once([0.0, 0.0]).chain(samples).flatten().map(f64::from).collect();
    ToneCurve::from_tag(&flat)
}
