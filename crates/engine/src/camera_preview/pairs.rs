use std::cell::OnceCell;

use super::hue_sat::{fit_chroma, fit_chroma_excluding, fit_hue_sat, hue_saturation};
use super::proxy::DARK_FLOOR;
#[cfg(test)]
use super::tone::highlights;
use super::tone::{FitContext, ToneFit, highlights_hold, keeps, keeps_highlights};
use super::{CameraLook, CameraTone, HsvTable, Mat3, REC2020, Rgb32f, ToneMap, luminance_2020};
use lightcraft_codecs::NamedSpace;
use lightcraft_pipeline::hue_sat::HueSat;

/// Fewest independent less-saturated midtones used to select a filtered fit.
const MIN_TONE_HOLDOUTS: usize = 32;

/// A fit must cut the held-out squared error to below this share of the fallback's.
pub(super) const MIN_IMPROVEMENT: f64 = 0.7;

/// ...and stay within this per-channel RMS of the camera JPEG (linear display values). On public
/// raw.pixls.us samples (eight Sony bodies) good fits that still beat the fallback 1.5–3× landed
/// at 0.065–0.093 (camera local tone, vignetting and lens processing that a global matrix + curve
/// cannot follow): visibly better renders that 0.055 rejected.
const MAX_HOLDOUT_RMS: f64 = 0.10;

pub(super) fn luma(p: [f64; 3]) -> f64 {
    p[0] * 0.2627 + p[1] * 0.6780 + p[2] * 0.0593
}

/// The finish stage's tone map and chroma curve (`lightcraft_pipeline::finish`) as processes before V28
/// apply them. The fit deliberately models that operator, not V28's bound along the colour ray: changing
/// it would change how older renders look on a refit.
pub(super) fn displayed(scene: [f64; 3], tone: &ToneMap) -> [f64; 3] {
    let scene = scene.map(|v| v.max(0.0));
    let y = luma(scene);
    if y <= 0.0 {
        return [0.0; 3];
    }
    let o = f64::from(tone.apply(y as f32));
    let k = f64::from(tone.chroma_scale(o as f32));
    scene.map(|v| o + (v * o / y - o) * k)
}

#[cfg(test)]
pub(super) fn fit_pairs(sensor: &Rgb32f, reference: &Rgb32f) -> Option<CameraLook> {
    fit_pairs_with(sensor, reference, None)
}

/// Largest luminance ratio within the 3×3 neighbourhood of pixel `i` (1 on flat areas, large on edges).
pub(super) fn local_contrast(image: &Rgb32f, i: usize) -> f32 {
    let (w, h) = (image.width, image.height);
    if w == 0 {
        return f32::INFINITY;
    }
    let (x, y) = (i % w, i / w);
    let (mut lo, mut hi) = (f32::INFINITY, 0f32);
    for row in y.saturating_sub(1)..(y + 2).min(h) {
        for col in x.saturating_sub(1)..(x + 2).min(w) {
            let l = image.data.get(row * w + col).map_or(0.0, |p| luminance_2020(*p));
            lo = lo.min(l);
            hi = hi.max(l);
        }
    }
    if hi.is_finite() { hi / lo.max(1e-4) } else { f32::INFINITY }
}

/// Training pairs (sensor → JPEG, unclipped midtones) and the wider set including highlights
/// (for the chroma curve); `None` when too few, or the photo has too little colour. With
/// `edge_limit`, pixels whose 3×3 neighbourhood in either proxy spans a larger luminance ratio
/// are left out: there a small geometric mismatch between the raw and its JPEG pairs unrelated
/// colours (see [`EDGE_CONTRAST`]).
pub(super) type Pair = ([f64; 3], [f64; 3]);

pub(super) type Pairs = Vec<Pair>;

pub(super) fn collect_pairs(sensor: &Rgb32f, reference: &Rgb32f, min_chroma: f32, edge_limit: Option<f32>, dark: bool) -> Option<(Pairs, Pairs)> {
    if (sensor.width, sensor.height) != (reference.width, reference.height) || sensor.data.len() != reference.data.len() {
        return None;
    }
    let mut pairs = Vec::new();
    // Highlights too (camera JPEGs bleach colours toward white there), for the chroma curve only.
    let mut bright = Vec::new();
    let mut colour = 0;
    for (i, (input, output)) in sensor.data.iter().zip(&reference.data).enumerate() {
        if edge_limit.is_some_and(|limit| local_contrast(sensor, i) > limit || local_contrast(reference, i) > limit) {
            continue;
        }
        let y = luminance_2020(*output);
        if !input.iter().all(|v| v.is_finite() && *v > 0.001 && *v < 1.5) || !output.iter().all(|v| v.is_finite() && *v >= 0.0) {
            continue;
        }
        if (0.015..=1.0).contains(&y) {
            bright.push((input.map(f64::from), output.map(f64::from)));
        }
        let floors = if dark { DARK_FLOOR } else { (0.015, 0.004) };
        if !colour_pair_above(*input, *output, floors) {
            continue;
        }
        let min = output.iter().copied().fold(f32::INFINITY, f32::min);
        let max = output.iter().copied().fold(0.0, f32::max);
        colour += usize::from(max - min > min_chroma);
        pairs.push((input.map(f64::from), output.map(f64::from)));
    }
    (pairs.len() >= 256 && colour >= pairs.len() / 20).then_some((pairs, bright))
}

/// The original colour-pair eligibility, also used to preserve its held-out split in tone fitting.
pub(super) fn colour_pair(input: [f32; 3], output: [f32; 3]) -> bool {
    colour_pair_above(input, output, (0.015, 0.004))
}

/// [`colour_pair`] with its lowest preview luminance and channel value given (`floors`: the usual 0.015 and 0.004, or
/// [`DARK_FLOOR`] for the tone-only fit of a DNG).
fn colour_pair_above(input: [f32; 3], output: [f32; 3], (ylo, clo): (f32, f32)) -> bool {
    input.iter().all(|v| v.is_finite() && *v > 0.001 && *v < 1.5)
        && output.iter().all(|v| *v > clo && *v < 0.98)
        && (ylo..0.85).contains(&luminance_2020(output))
}

#[derive(Clone, Copy)]
struct ToneSample {
    scene: f64,
    jpeg: f64,
    held: bool,
    saturated: bool,
}

impl ToneSample {
    fn display_errors(&self, original: &CameraTone, filtered: &CameraTone) -> (f64, f64) {
        let target = self.jpeg.powf(1.0 / 2.2);
        let error = |tone: &CameraTone| (f64::from(tone.apply(self.scene as f32)).powf(1.0 / 2.2) - target).abs();
        (error(original), error(filtered))
    }
}

/// Extra inputs of a tone fit besides the colour pairs.
#[derive(Clone, Copy, Default)]
pub(super) struct ToneExtras<'a> {
    /// Pairs that train the tone curve and nothing else ([`fit_partial`]'s bright pairs, above
    /// the dark set's range): the two thirds that the caller doesn't hold out, by their own index,
    /// join the training of both curves.
    pub tone_only: &'a [Pair],
    /// The midtone fit also trains on some dark pairs (a DNG's).
    pub dark_midtones: bool,
}

/// Fit tone independently of colour eligibility when enough dark JPEG signal is available.
/// The original pairs and their split still own the colour fit and its acceptance gates.
/// Luminance needs no channel ratios, so the binned proxy can use a lower sensor floor and
/// keep JPEG pixels with a channel near black. Quantile medians limit the effect of noise.
pub(super) fn fit_tone_with_shadows(
    fit: ToneFit,
    pairs: &[([f64; 3], [f64; 3])],
    sensor: &Rgb32f,
    reference: &Rgb32f,
    edge_limit: Option<f32>,
    dark_midtones: bool,
    colour: impl Fn([f64; 3]) -> [f64; 3],
) -> Option<CameraTone> {
    fit_tone_choices(fit, pairs, ToneExtras { dark_midtones, ..ToneExtras::default() }, sensor, reference, edge_limit, colour)
        .map(|(selected, _)| selected)
}

/// The selected curve and, only when filtering replaced it, the original curve.
pub(super) fn fit_tone_choices(
    fit: ToneFit,
    pairs: &[([f64; 3], [f64; 3])],
    extras: ToneExtras,
    sensor: &Rgb32f,
    reference: &Rgb32f,
    edge_limit: Option<f32>,
    colour: impl Fn([f64; 3]) -> [f64; 3],
) -> Option<(CameraTone, Option<CameraTone>)> {
    let ToneExtras { tone_only, dark_midtones } = extras;
    let sample = |input, output, held| ToneSample {
        scene: luma(colour(input).map(|v| v.max(0.0))),
        jpeg: luma(output),
        held,
        saturated: hue_saturation(output).is_some_and(|(_, saturation)| saturation > 0.9),
    };
    let midtones: Vec<_> = pairs.iter().enumerate().map(|(i, &(x, y))| sample(x, y, i % 3 == 0)).collect();
    let tone_only: Vec<_> = tone_only.iter().enumerate().map(|(i, &(x, y))| sample(x, y, i % 3 == 0)).collect();
    let mut eligible = Vec::new();
    let mut shadow_holdouts = Vec::new();
    let (mut colour_index, mut extra_index, mut dng_index) = (0, 0, 0);
    for (i, (input, output)) in sensor.data.iter().zip(&reference.data).enumerate() {
        if edge_limit.is_some_and(|limit| local_contrast(sensor, i) > limit || local_contrast(reference, i) > limit) {
            continue;
        }
        // About one 8-bit sRGB code above black: don't learn a flat black segment from
        // JPEG compression. The sensor proxy averages many samples before this test.
        if !input.iter().all(|v| v.is_finite() && *v > 0.0001 && *v < 1.5)
            || !output.iter().all(|v| v.is_finite() && *v >= 0.0)
            || !(0.0003..0.85).contains(&luminance_2020(*output))
        {
            continue;
        }
        // A colour holdout must never enter tone training just because the wider sample set
        // changes its index. Split the extra samples separately, keeping every colour index.
        let index = if colour_pair(*input, *output) { &mut colour_index } else { &mut extra_index };
        let held = *index % 3 == 0;
        *index += 1;
        let p = sample(input.map(f64::from), output.map(f64::from), held);
        // The DNG midtone fit also trains on some dark pairs, using a separate every-third split.
        let held_in_midtones = if dark_midtones && colour_pair_above(*input, *output, DARK_FLOOR) {
            let held = dng_index % 3 == 0;
            dng_index += 1;
            held
        } else {
            true
        };
        if p.scene.is_finite() && p.scene > 0.0 {
            if held && held_in_midtones && !p.saturated && p.jpeg < 0.015 {
                shadow_holdouts.push(p);
            }
            eligible.push(p);
        }
    }

    let (original, original_has_toe) = fit_sampled_tone(fit, &midtones, &eligible, &tone_only, false)?;
    // The camera JPEG can brighten a strongly coloured area such as the LED wall in #4898.
    // Linear Rec.2020 HSV saturation above 0.9 also includes some display oranges.
    if !midtones.iter().chain(&eligible).any(|p| p.saturated) {
        return Some((original, None));
    }
    let Some((filtered, filtered_has_toe)) = fit_sampled_tone(fit, &midtones, &eligible, &tone_only, true) else { return Some((original, None)) };
    if filtered == original {
        return Some((original, None));
    }

    // Choose the curve on less-saturated midtones both fits held out. DNG midtones include
    // extra dark pairs, so their split can differ from the wider fit's colour-pair split.
    let mut colour_index = 0;
    let profile = lightcraft_pipeline::profiling();
    let mut group_errors = [(0.0, 0.0, 0usize); 2];
    for (&(input, output), p) in pairs.iter().zip(&midtones) {
        if !colour_pair(input.map(|v| v as f32), output.map(|v| v as f32)) {
            continue;
        }
        let wide_held = colour_index % 3 == 0;
        colour_index += 1;
        if p.held && wide_held && (!p.saturated || profile) {
            let (before, after, count) = &mut group_errors[usize::from(p.saturated)];
            let (old_error, new_error) = p.display_errors(&original, &filtered);
            *before += old_error;
            *after += new_error;
            *count += 1;
        }
    }
    let (before, after, held) = group_errors[0];
    // Require a mean improvement of half a display code, the rounding half-step of an 8-bit JPEG.
    let to_codes = 255.0 / held.max(1) as f64;
    let midtones_improve = held >= MIN_TONE_HOLDOUTS && before * to_codes - after * to_codes >= 0.5;
    // A midtone-only replacement for a measured toe must also preserve the observed shadows.
    let use_filtered = if midtones_improve && original_has_toe && !filtered_has_toe {
        let mut gain = 0.0;
        for p in &shadow_holdouts {
            let (old_error, new_error) = p.display_errors(&original, &filtered);
            gain += old_error - new_error;
        }
        !shadow_holdouts.is_empty() && gain >= 0.0
    } else {
        midtones_improve
    };
    if profile {
        for (group, (before, after, count)) in ["less-saturated", "saturated"].into_iter().zip(group_errors) {
            if count > 0 {
                let to_codes = 255.0 / count as f64;
                let (before, after) = (before * to_codes, after * to_codes);
                eprintln!(
                    "[profile] camera tone: {count} {group} held-out pairs, mean absolute display error {before:.3} -> {after:.3} codes, filtered {use_filtered}"
                );
            } else {
                eprintln!("[profile] camera tone: no {group} held-out pairs, filtered {use_filtered}");
            }
        }
    }
    Some(if use_filtered { (filtered, Some(original)) } else { (original, None) })
}

/// Fit the midtones and select the wider curve only when its toe helps held-out dark pixels.
/// The training of both curves also holds the `tone_only` samples that are not held out.
fn fit_sampled_tone(
    fit: ToneFit,
    midtones: &[ToneSample],
    eligible: &[ToneSample],
    tone_only: &[ToneSample],
    filter_saturated: bool,
) -> Option<(CameraTone, bool)> {
    let use_sample = |p: &&ToneSample| !filter_saturated || !p.saturated;
    let training =
        |samples: &[ToneSample]| samples.iter().chain(tone_only).filter(use_sample).filter(|p| !p.held).map(|p| (p.scene, p.jpeg)).collect();
    let original = fit.fit(training(midtones)).map(|tone| (tone, false));
    // The less-saturated pixels must span enough midtones to support a global curve.
    if filter_saturated && original.is_none() {
        return None;
    }
    let dark = eligible.iter().filter(use_sample).filter(|p| p.jpeg < 0.015).count();
    let held: Pairs = eligible.iter().filter(use_sample).filter(|p| p.held && p.jpeg < 0.015).map(|p| ([p.scene; 3], [p.jpeg; 3])).collect();
    // Sparse or uncorrelated shadow noise cannot teach a toe. Tied JPEG levels share a rank,
    // so a single quantized grey also keeps the original curve.
    if dark < 96 || held.len() < 32 || rank_correlation_ties(&held) < PARTIAL_MIN_RANK_CORRELATION {
        return original;
    }
    let Some(candidate) = fit.fit(training(eligible)) else { return original };
    let error = |tone: &CameraTone| -> f64 {
        held.iter().map(|(x, y)| (f64::from(tone.apply(x[0] as f32)).powf(1.0 / 2.2) - y[0].powf(1.0 / 2.2)).powi(2)).sum()
    };
    // A wider histogram must also help independent dark pixels, not just redistribute the
    // knots. The usual held-out gates still check the completed look on the colour pairs.
    if let Some((old, _)) = original {
        let (before, after) = (error(&old), error(&candidate));
        if lightcraft_pipeline::profiling() {
            eprintln!("[profile] camera toe: {dark} dark pairs, held-out error {before:.5} -> {after:.5}");
        }
        if !after.is_finite() || after >= before * 0.99 {
            return original;
        }
    }
    Some((candidate, true))
}

/// Whether a matrix fitted to one photo's camera JPEG can be a camera's colour: in every row the
/// channel's own input weighs at least [`MIN_OWN_TO_CROSS`] times any other channel's positive
/// weight. A fit on a proxy with few saturated colours can pass the holdout gates with a row such as blue = 2.97·R − 4.50·G + 2.57·B (a Canon EOS 400D CR2, #3973; also
/// #3452), which gives a saturated orange as much blue as red and turns it magenta. Such a fit is
/// refused by [`fit_matrix`] for standard per-photo and pooled fits, and a stored profile's matrix is held to it too
/// (`camera_profiles`), so the photo falls back as when no matrix can be fitted (the camera's
/// measured spectral matrices, where there are some).
pub(crate) fn plausible_matrix(m: &Mat3) -> bool {
    (0..3).all(|r| (0..3).all(|c| c == r || m.0[r][c] <= 0.0 || m.0[r][r] >= MIN_OWN_TO_CROSS * m.0[r][c]))
}

/// How many times a row's own weight must exceed any positive weight of another channel's input
/// ([`plausible_matrix`]). Measured on blue rows: the refused fits have 0.87 (#3973's refit,
/// `[2.97, −4.50, 2.57]`), 1.15 (its fit on all pixels, `[2.07, −3.37, 2.38]`) and 0.88 (#3452,
/// `[−1.9, 1.58, 1.39]`), and turn oranges magenta or greens blue; a Canon EOS 6D fit that renders a
/// turquoise scene like its camera JPEG has 2.08 (`[1.86, −4.65, 3.87]`, review of #3992).
const MIN_OWN_TO_CROSS: f64 = 1.5;

/// How much a matrix tints grey: the largest over the smallest row sum, i.e. of the channels of
/// `M·(1,1,1)`, the image of a neutral (luminance-normalised grey is (1, 1, 1)). 1 is neutral;
/// [`f64::INFINITY`] when the smallest row sum is not positive or anything is not finite.
pub(super) fn neutral_tint(m: &Mat3) -> f64 {
    channel_ratio(m.0.map(|row| row.iter().sum::<f64>()))
}

fn channel_ratio(sums: [f64; 3]) -> f64 {
    let (min, max) = sums.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), &v| (lo.min(v), hi.max(v)));
    if sums.iter().all(|v| v.is_finite()) && min > 0.0 { max / min } else { f64::INFINITY }
}

/// The largest [`neutral_tint`] [`fit_matrix`] keeps without anchoring grey. The camera JPEG renders
/// greys neutral at the as-shot white the fit trains on, so a good fit has a tint near 1: a Nikon Z 7II
/// photo's fit 1.013, the 13 bundled pooled profiles 1.010 to 1.070 (ILCE-7CR the highest). A Sony
/// ILCE-7RM3 frame that is almost all olive and yellow bokeh passed every holdout gate (RMS 0.106 to
/// 0.019) with a tint of 1.45, which renders whites cream and blues grey (#5230).
pub(super) const MAX_NEUTRAL_TINT: f64 = 1.10;

/// The multiples of the training gram's mean diagonal tried, in increasing order, as the weight of
/// the grey anchor by [`fit_matrix`].
const ANCHOR_SHARES: [f64; 8] = [1.0 / 16.0, 1.0 / 8.0, 1.0 / 4.0, 1.0 / 2.0, 1.0, 2.0, 4.0, 8.0];

/// The largest negative weight of another channel in a fit that needed the grey anchor. The anchor holds only the row
/// sums, so two large weights can still cancel on the few hues the photo has and turn every other hue: an indoor flash
/// photo from a NIKON D800E got blue = 0.51·R − 3.60·G + 4.11·B, with pink skin and neon green leaves (#6584). Anchored
/// fits of eight other Nikon models reach −1.62 (a D3100), the one of #5230 about −1.4. A fit that keeps grey by itself
/// has hues enough to measure such a weight (the EOS 6D's −4.65, [`MIN_OWN_TO_CROSS`]) and is not held to this.
const MAX_ANCHORED_CANCELLATION: f64 = 2.5;

/// Solve the ridge-regularised least squares `M·gram = cross` with the pair grey to grey added at
/// weight `anchor` (`anchor·n·nᵀ` on both sides, n = (1, 1, 1)); `anchor` 0 is the plain fit.
fn solve_matrix(gram: &[[f64; 3]; 3], cross: &[[f64; 3]; 3], regularization: f64, anchor: f64) -> Option<Mat3> {
    let (mut gram, mut cross) = (*gram, *cross);
    for row in 0..3 {
        for col in 0..3 {
            gram[row][col] += anchor;
            cross[row][col] += anchor;
        }
        gram[row][row] += regularization;
        cross[row][row] += regularization;
    }
    Some(Mat3(cross).mul(&Mat3(gram).inverse()?))
}

fn sane_matrix(m: &Mat3) -> bool {
    m.0.iter().flatten().all(|v| v.is_finite() && v.abs() < 8.0)
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum FitPolicy {
    #[default]
    StandardPhoto,
    /// A curve-less imported profile keeps the ordinary fit's tone through process V17.
    DcpTone,
    InfraredPhoto,
    Pooled,
}

impl FitPolicy {
    fn anchors_grey(self) -> bool {
        matches!(self, Self::StandardPhoto | Self::DcpTone)
    }

    fn allows_channel_weights(self, matrix: &Mat3) -> bool {
        self == Self::InfraredPhoto || plausible_matrix(matrix)
    }
}

/// Ridge-regularised 3×3 chromaticity matrix (luminance-normalised RGB) on the training pairs.
///
/// A standard per-photo fit can pass every holdout gate and still extrapolate a tint for grey
/// ([`neutral_tint`] over [`MAX_NEUTRAL_TINT`], #5230). It tries the smallest weight (of
/// [`ANCHOR_SHARES`]) that brings grey back with a plausible matrix, preserving as much of the
/// JPEG's measured colour as possible, and refuses the fit when channels cancel too strongly in it
/// ([`MAX_ANCHORED_CANCELLATION`]). Pooled pairs measure grey across photos. An infrared
/// photo's JPEG can map sensor neutrals to a tint and use cross-channel weights.
pub(super) fn fit_matrix(pairs: &[Pair], policy: FitPolicy) -> Option<Mat3> {
    matrix_fits(pairs)?.regularized(policy)
}

/// Keep the ordinary ridge fit for pooled profiles and partial looks. For a full per-photo look
/// the same normal equations also yield the least-squares fit, before the pull toward identity.
struct MatrixFits {
    gram: [[f64; 3]; 3],
    cross: [[f64; 3]; 3],
    trace: f64,
    plain: Mat3,
    least_squares: Mat3,
}

fn matrix_fits(pairs: &[Pair]) -> Option<MatrixFits> {
    let mut gram = [[0.0; 3]; 3];
    let mut cross = [[0.0; 3]; 3];
    for (i, (x, y)) in pairs.iter().enumerate() {
        if i % 3 == 0 {
            continue;
        }
        let (lx, ly) = (luma(*x), luma(*y));
        if lx <= 0.0 || ly <= 0.0 {
            continue;
        }
        for row in 0..3 {
            for col in 0..3 {
                // Normalising by luminance prevents a camera S-curve from corrupting colour.
                gram[row][col] += x[row] * x[col] / (lx * lx);
                cross[row][col] += y[row] * x[col] / (ly * lx);
            }
        }
    }
    let trace: f64 = (0..3).map(|i| gram[i][i]).sum();
    let inverse = Mat3(gram).inverse()?;
    let condition = trace * (0..3).map(|i| inverse.0[i][i].abs()).sum::<f64>();
    if trace <= 0.0 || !condition.is_finite() || condition > 1e6 {
        return None;
    }
    let least_squares = Mat3(cross).mul(&inverse);
    let regularization = trace * 1e-4;
    let matrix = solve_matrix(&gram, &cross, regularization, 0.0)?;
    if !sane_matrix(&matrix) {
        return None;
    }
    Some(MatrixFits { gram, cross, trace, plain: matrix, least_squares })
}

impl MatrixFits {
    fn anchored(&self, regularization: f64, anchor: f64) -> Option<Mat3> {
        let m = solve_matrix(&self.gram, &self.cross, regularization, anchor)?;
        let cancels = m.0.iter().flatten().any(|&weight| weight < -MAX_ANCHORED_CANCELLATION);
        (sane_matrix(&m) && plausible_matrix(&m) && !cancels && neutral_tint(&m) <= MAX_NEUTRAL_TINT).then_some(m)
    }

    fn regularized(&self, policy: FitPolicy) -> Option<Mat3> {
        let matrix = self.plain;
        let accepted = policy.allows_channel_weights(&matrix);
        if !accepted && lightcraft_pipeline::profiling() {
            eprintln!(
                "[profile] camera look: fitted matrix {:?} refused: a row's own weight is under {MIN_OWN_TO_CROSS}× another channel's",
                matrix.0
            );
        }
        let tint = neutral_tint(&matrix);
        if !policy.anchors_grey() || tint <= MAX_NEUTRAL_TINT {
            return accepted.then_some(matrix);
        }
        let anchored = ANCHOR_SHARES.iter().find_map(|&share| self.anchored(self.trace * 1e-4, share * self.trace / 3.0).map(|m| (m, share)));
        if lightcraft_pipeline::profiling() {
            match &anchored {
                Some((_, share)) => eprintln!(
                    "[profile] camera look: fitted matrix {:?} tinted grey by {tint:.3}×; refitted with a grey anchor of {share} of the mean gram diagonal",
                    matrix.0
                ),
                None => {
                    eprintln!("[profile] camera look: fitted matrix {:?} tinted grey by {tint:.3}× and no grey anchor fixes it: refused", matrix.0)
                }
            }
        }
        anchored.map(|(candidate, _)| candidate)
    }

    /// One grey pair with the energy of the training samples doubles the
    /// trace, so the ridge towards identity doubles too.
    fn reflection_matrix(&self) -> Option<Mat3> {
        self.anchored(self.trace * 2e-4, self.trace / 3.0)
    }
}

/// The ridge penalty scales with the whole Gram matrix. In a mostly neutral photo the neutral
/// direction dominates its trace, so it can suppress even a well-measured difference between
/// channels (a small green subject turns olive). Let the remaining third of the pairs decide
/// whether that difference is signal. Both matrices must satisfy the fitting policy's bounds.
pub(super) fn improves_chromaticity(pairs: &[Pair], regularized: &Mat3, least_squares: &Mat3, policy: FitPolicy) -> bool {
    if !sane_matrix(least_squares)
        || !policy.allows_channel_weights(least_squares)
        || (policy.anchors_grey() && neutral_tint(least_squares) > MAX_NEUTRAL_TINT)
    {
        return false;
    }
    let mut before = 0.0;
    let mut after = 0.0;
    for (x, y) in pairs.iter().step_by(3) {
        let x = x.map(|v| v / luma(*x));
        let y = y.map(|v| v / luma(*y));
        let a = regularized.apply(x);
        let b = least_squares.apply(x);
        for c in 0..3 {
            before += (a[c] - y[c]).powi(2);
            after += (b[c] - y[c]).powi(2);
        }
    }
    after < before * MIN_IMPROVEMENT
}

/// Neighbourhood luminance ratio above which a pixel counts as an edge for the second attempt
/// of [`search_ordered`]. Camera JPEGs are often lens-corrected (Sony "Distortion Comp.: Auto",
/// compacts and kit zooms): on a 51 mm ILCE-7RM2 shot of a glass façade the JPEG is up to 15 px
/// of 1440 (about one proxy pixel) off the raw, and the fit failed the gate on the mismatched
/// window frames alone (held-out RMS 0.111; 0.059 for the same shot with distortion correction
/// off). Away from edges: 0.049. Issue #232.
pub(super) const EDGE_CONTRAST: f32 = 3.0;

/// The look on all pixels (the search of [`search_ordered`] with [`TONE_FITS`]), as before
/// clipped pixels were left out.
#[cfg(test)]
pub(super) fn fit_pairs_with(sensor: &Rgb32f, reference: &Rgb32f, colour: Option<(Mat3, Option<HsvTable>)>) -> Option<CameraLook> {
    fit_pairs_ordered(sensor, reference, colour, TONE_FITS)
}

/// The look from [`search_ordered`] without its attempt.
#[cfg(test)]
pub(super) fn fit_pairs_ordered(
    sensor: &Rgb32f,
    reference: &Rgb32f,
    colour: Option<(Mat3, Option<HsvTable>)>,
    order: &[ToneFit],
) -> Option<CameraLook> {
    search_ordered(sensor, reference, colour, order, &FitContext { pairs: highlights(sensor, reference), ..FitContext::default() })
        .map(|(look, _)| look)
}

/// The tone fits the search tries, in order: the first whose look passes the acceptance gates is
/// used. Quantile matching comes first because it cannot produce flat steps; the
/// conditional-median fit follows because on a few photos (compacts, early Micro Four Thirds) its
/// slightly lower held-out error is what clears the gates, and a photo must not lose its look to
/// the change of fit.
pub(super) const TONE_FITS: &[ToneFit] = &[ToneFit::Quantile, ToneFit::ConditionalMedian];

/// One attempt of the search: tone fit, the camera profile's colour or the photo's own, all pixels
/// or only those away from edges.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Attempt {
    pub(super) tone: ToneFit,
    pub(super) profile: bool,
    pub(super) away_from_edges: bool,
    /// Train on the dark end of the preview too ([`DARK_FLOOR`]): the tone-only fit of a DNG.
    pub(super) dark: bool,
}

/// The photo's look and the attempt that produced it: its own matrix (with and without a
/// hue/saturation table), or the given colour model (a camera profile's, in the sensor proxy's
/// space), each completed with a tone and chroma curve fitted to this photo. Per tone fit in
/// `order`: the camera profile's colour (when there is one), then the photo's own, as a different
/// picture style can make a camera profile fail the gates; each fitted on all pixels and, when that
/// fails the gates, once more on the pixels away from edges (same gates): there colour pairs stay
/// valid when the camera JPEG's geometry differs slightly from the raw's (issue #232). The whole
/// search runs with one tone fit before the next is tried, so the conditional-median fallback
/// accepts exactly what the previous releases accepted. An infrared search with a profile tries
/// only that profile, after the caller has tried both per-photo fits.
pub(super) fn search_ordered(
    sensor: &Rgb32f,
    reference: &Rgb32f,
    colour: Option<(Mat3, Option<HsvTable>)>,
    order: &[ToneFit],
    bright: &FitContext,
) -> Option<(CameraLook, Attempt)> {
    let profiles: &[bool] = match (colour.is_some(), bright.policy) {
        (false, _) => &[false],
        (true, FitPolicy::InfraredPhoto) => &[true],
        (true, _) => &[true, false],
    };
    order.iter().find_map(|&tone| {
        profiles.iter().find_map(|&profile| {
            [false, true].into_iter().find_map(|away_from_edges| {
                let attempt = Attempt { tone, profile, away_from_edges, dark: false };
                fit_attempt(sensor, reference, &colour, attempt, bright).map(|look| (look, attempt))
            })
        })
    })
}

pub(super) fn fit_attempt(
    sensor: &Rgb32f,
    reference: &Rgb32f,
    colour: &Option<(Mat3, Option<HsvTable>)>,
    attempt: Attempt,
    bright: &FitContext,
) -> Option<CameraLook> {
    let colour = if attempt.profile { colour.clone() } else { None };
    fit_pairs_on(sensor, reference, colour, attempt.away_from_edges.then_some(EDGE_CONTRAST), attempt.tone, attempt.dark, bright)
}

fn fit_pairs_on(
    sensor: &Rgb32f,
    reference: &Rgb32f,
    colour: Option<(Mat3, Option<HsvTable>)>,
    edge_limit: Option<f32>,
    tone_fit: ToneFit,
    dark: bool,
    highlights: &FitContext,
) -> Option<CameraLook> {
    // A known colour model needs enough signal for tone fitting, not a scene rich enough to
    // learn a new colour matrix. Still reject monochrome references.
    let (pairs, bright) = collect_pairs(sensor, reference, if colour.is_some() { 0.005 } else { 0.05 }, edge_limit, dark)?;
    let original_tone = ToneMap::new(0.0, 0.0, 0.0);
    let before: f64 = pairs
        .iter()
        .step_by(3)
        .map(|(x, target)| {
            let original = displayed(*x, &original_tone);
            (0..3).map(|c| (original[c] - target[c]).powi(2)).sum::<f64>()
        })
        .sum();
    // Whether a completed look's held-out error misses the final gates below.
    let misses_gates =
        |after: f64, samples: usize| samples == 0 || after >= before * MIN_IMPROVEMENT || after / samples as f64 > MAX_HOLDOUT_RMS.powi(2);
    let fit = |matrix: Mat3, tables: Vec<Option<HsvTable>>, reflection: bool| {
        // Matrix + table when the table helps the held-out pixels, else the matrix alone. Chosen by
        // error in gamma-encoded display values (closer to what is seen: in linear values a slightly
        // missed bright rock outweighs a clearly wrong dark shirt); the acceptance gates below stay linear.
        let mut best: Option<(f64, f64, usize, CameraLook)> = None;
        for hue_sat in tables {
            let correction = hue_sat.as_ref().and_then(HueSat::new);
            let colour = |x: [f64; 3]| {
                let p = matrix.apply(x);
                correction.as_ref().map_or(p, |c| c.apply(p.map(|v| v as f32)).map(f64::from))
            };
            let extras = ToneExtras { dark_midtones: dark, ..ToneExtras::default() };
            let Some((selected, original)) = fit_tone_choices(tone_fit, &pairs, extras, sensor, reference, edge_limit, colour) else { continue };
            // The look completed with `curve`: chroma fitted, highlights checked, held-out error measured.
            let complete = |curve: CameraTone| {
                let mut look = CameraLook { matrix, tone: curve, hue_sat: hue_sat.clone() };
                if let Some(tone) = fit_chroma(&bright, &look) {
                    look.tone = tone;
                }
                if reflection {
                    look.tone = reflection_chroma(look.tone, sensor, reference, highlights, colour);
                }
                let tone = ToneMap::camera(&look.tone, 0.0, 0.0, 0.0);
                if !highlights_hold(&look.tone, highlights, colour) {
                    return None;
                }
                let (mut linear, mut perceptual, mut samples) = (0.0, 0.0, 0);
                for (x, target) in pairs.iter().step_by(3) {
                    let corrected = displayed(colour(*x), &tone);
                    for c in 0..3 {
                        linear += (corrected[c] - target[c]).powi(2);
                        perceptual += (corrected[c].max(0.0).powf(1.0 / 2.2) - target[c].max(0.0).powf(1.0 / 2.2)).powi(2);
                        samples += 1;
                    }
                }
                (linear.is_finite() && perceptual.is_finite()).then_some((perceptual, linear, samples, look))
            };
            let mut scored = complete(selected);
            // The filtered curve's look can fail where the original curve's passes: the saturated colours
            // it no longer trained on are still held out here.
            if let Some(original) = original
                && scored.as_ref().is_none_or(|s| misses_gates(s.1, s.2))
                && let Some(fallback) = complete(original).filter(|s| !misses_gates(s.1, s.2))
            {
                scored = Some(fallback);
            }
            if let Some(scored) = scored
                && best.as_ref().is_none_or(|b| scored.0 < b.0)
            {
                best = Some(scored);
            }
        }
        let (_, after, samples, look) = best?;
        if lightcraft_pipeline::profiling() {
            eprintln!(
                "[profile] camera look holdout RMS {:.5} -> {:.5} ({samples} channels{}{})",
                (before / samples as f64).sqrt(),
                (after / samples as f64).sqrt(),
                if edge_limit.is_some() { ", away from edges" } else { "" },
                if tone_fit == ToneFit::ConditionalMedian { ", conditional-median tone" } else { "" }
            );
        }
        if misses_gates(after, samples) {
            return None;
        }
        Some((look, after))
    };
    if let Some((matrix, table)) = colour {
        return fit(matrix, vec![table], false).map(|(look, _)| look);
    }
    let policy = highlights.policy;
    let matrices = matrix_fits(&pairs)?;
    let per_photo = |m, reflection| fit(m, vec![fit_hue_sat(&pairs, &m), None], reflection);
    let ordinary = matrices.regularized(policy);
    // Test the severe extrapolation before #5230 corrects it. A small tint
    // alone is common even in well-measured scenes (including coloured LEDs).
    let check_white = policy == FitPolicy::StandardPhoto && !highlights.pairs.is_empty() && neutral_tint(&matrices.plain) > 2.0;
    // When all grey anchors fail, a plausible plain fit can still serve as the
    // comparison for a reflection. Never return that rejected fit.
    let matrix = match ordinary {
        Some(m) => m,
        None if check_white && plausible_matrix(&matrices.plain) => matrices.plain,
        None => return None,
    };
    let mut best = per_photo(matrix, false)?;
    if ordinary.is_some()
        && improves_chromaticity(&pairs, &matrix, &matrices.least_squares, policy)
        && let Some(candidate) = per_photo(matrices.least_squares, false)
        && held_colour_error(&pairs, &candidate.0, highlights.dro) < held_colour_error(&pairs, &best.0, highlights.dro)
    {
        best = candidate;
    }
    let (look, error) = best;
    if check_white {
        let white = rendered_white(&look);
        if channel_ratio(white) > 1.05
            && let Some(old) = reflection_error(white, &look.tone, highlights)
            && let Some((retry, new_error)) = matrices.reflection_matrix().and_then(|m| per_photo(m, true))
            && let Some(new) = reflection_error(rendered_white(&retry), &retry.tone, highlights)
            && new < old
            && new_error + new < error + old
        {
            return Some(retry);
        }
    }
    ordinary.map(|_| look)
}

/// Balanced grey through the same colour correction as the render, before tone mapping.
fn rendered_white(look: &CameraLook) -> [f64; 3] {
    let white = look.matrix.apply([1.0; 3]);
    match look.hue_sat.as_ref().and_then(HueSat::new) {
        Some(correction) => correction.apply(white.map(|v| v as f32)).map(f64::from),
        None => white,
    }
}

/// Distance from white relative to the tolerance for a near-white JPEG highlight.
/// A clipped channel makes the whole pixel unreliable.
fn white_distance(y: [f64; 3], space: Option<NamedSpace>) -> f64 {
    if jpeg_clipped(y, space) {
        return f64::INFINITY;
    }
    let light = luma(y);
    y.iter().map(|v| (*v - light).abs()).fold(0.0, f64::max) / 0.1
}

/// A neutral matrix can still amplify small channel differences around a glint.
/// Interpolation towards the last two chroma nodes starts just above 5/7.
/// Keep the unfiltered JPEG check there, including clipped sensor samples.
fn reflection_chroma(
    tone: CameraTone,
    sensor: &Rgb32f,
    reference: &Rgb32f,
    highlights: &FitContext,
    colour: impl Fn([f64; 3]) -> [f64; 3],
) -> CameraTone {
    let jpeg_space = highlights.jpeg_space;
    let limit = reference
        .data
        .iter()
        .filter(|p| luminance_2020(**p) > 5.0 / 7.0)
        .map(|p| white_distance(p.map(f64::from), jpeg_space))
        .reduce(f64::max)
        .unwrap_or(1.0);
    if limit >= 1.0 {
        return tone;
    }
    let mut curve = *tone.chroma();
    for node in curve.iter_mut().rev().take(2) {
        *node = node.min(limit as f32);
    }
    let Some(capped) = tone.with_chroma(curve) else { return tone };
    // Even below 5/7 the finish can propagate the cap back along a coloured
    // ray. Keep the matrix retry, but skip its cap if it bleaches another colour.
    let finish = |t: CameraTone| {
        let used = if highlights.dro { super::look_fit::dro_off(&t) } else { t };
        ToneMap::camera_rolloff_hdr(&super::colour::smoothed_tone(&used), 0.0, 0.0, 0.0, 1.0)
    };
    let (before, after) = (finish(tone), finish(capped));
    let before = lightcraft_pipeline::finish::camera_chroma_sdr(&before);
    let after = lightcraft_pipeline::finish::camera_chroma_sdr(&after);
    for (x, y) in sensor.data.iter().zip(&reference.data) {
        if x.iter().all(|v| v.is_finite()) && white_distance(y.map(f64::from), jpeg_space) >= 1.0 {
            let scene = colour(x.map(f64::from)).map(|v| v.max(0.0) as f32);
            if after(scene) < before(scene) {
                return tone;
            }
        }
    }
    capped
}

/// A clipped sensor proxy can no longer tell us the colour of the light. Compare
/// balanced white at the luminance of each near-white, unclipped JPEG highlight.
/// Their mean squared distance counts as one extra pixel alongside the holdouts.
pub(super) fn reflection_error(white: [f64; 3], tone: &CameraTone, highlights: &FitContext) -> Option<f64> {
    // Each look's tone sets the display luminance at which its chroma curve applies.
    // Match luminance to the JPEG only after that step.
    let used = if highlights.dro { super::look_fit::dro_off(tone) } else { *tone };
    let white = displayed(white, &ToneMap::camera(&super::colour::smoothed_tone(&used), 0.0, 0.0, 0.0));
    let light = luma(white);
    if light <= 0.0 {
        return None;
    }
    let (mut error, mut count) = (0.0, 0);
    for &(_, y) in &highlights.pairs {
        let target = luma(y);
        if white_distance(y, highlights.jpeg_space) > 1.0 {
            continue;
        }
        for c in 0..3 {
            error += (white[c] * target / light - y[c]).powi(2);
        }
        count += 1;
    }
    (count > 0).then(|| error / f64::from(count))
}

/// Compare the visible colour of two accepted full looks. A luminance difference in a bright
/// neutral area should not outweigh missing colour on a subject. Use the same tone the render
/// receives (including the DRO replacement), and compare the two colour axes of Oklab.
fn held_colour_error(pairs: &[Pair], look: &CameraLook, dro: bool) -> f64 {
    use lightcraft_color::perceptual::oklab_from_2020;
    let used = if dro { super::look_fit::dro_off(&look.tone) } else { look.tone };
    let tone = ToneMap::camera(&used, 0.0, 0.0, 0.0);
    let table = look.hue_sat.as_ref().and_then(HueSat::new);
    pairs
        .iter()
        .step_by(3)
        .map(|(x, y)| {
            let scene = look.matrix.apply(*x);
            let scene = table.as_ref().map_or(scene, |t| t.apply(scene.map(|v| v as f32)).map(f64::from));
            let p = oklab_from_2020(displayed(scene, &tone).map(|v| v as f32));
            let target = oklab_from_2020(y.map(|v| v as f32));
            f64::from((p[1] - target[1]).powi(2) + (p[2] - target[2]).powi(2))
        })
        .sum()
}

/// Weight of the photo's own colour matrix in a [`fit_partial`] look; the rest is the identity (the
/// neutral fallback's generic camera ≈ sRGB colour). On the CC0 archive's proxies, with the
/// matrix at full weight 2 of the 23 colourful photos without a look came out more than 2° further
/// from the camera's hues than the neutral fallback, at half weight none (median hue error 9.6° with
/// the generic colour, which the tone and chroma curves make visible, 5.1° at half weight).
const PARTIAL_MATRIX_WEIGHT: f64 = 0.5;

/// Smallest rank correlation of scene and camera JPEG luminance over a [`fit_partial`] look's pairs:
/// the JPEG must show the same picture. A look that only matches the brightness distribution of an
/// unrelated picture can still beat the dark neutral fallback pixel for pixel. On the CC0 archive's
/// proxies the accepted full looks have 0.55 or more, lens-corrected compacts without one 0.53–0.77,
/// three old Coolpix files whose raw decodes wrongly 0.07–0.27.
pub(super) const PARTIAL_MIN_RANK_CORRELATION: f64 = 0.5;

/// Spearman rank correlation of the scene's and the JPEG's luminance over `pairs`.
fn rank_correlation(pairs: &[([f64; 3], [f64; 3])]) -> f64 {
    let ranks = |values: Vec<f64>| {
        let mut order: Vec<usize> = (0..values.len()).collect();
        order.sort_by(|a, b| values[*a].total_cmp(&values[*b]));
        let mut ranks = vec![0.0; values.len()];
        for (rank, i) in order.into_iter().enumerate() {
            ranks[i] = rank as f64;
        }
        ranks
    };
    let scene = ranks(pairs.iter().map(|(x, _)| luma(*x)).collect());
    let jpeg = ranks(pairs.iter().map(|(_, y)| luma(*y)).collect());
    let mean = (pairs.len() as f64 - 1.0) / 2.0;
    let (covariance, variance) =
        scene.iter().zip(&jpeg).fold((0.0, 0.0), |(c, v), (a, b)| (c + (a - mean) * (b - mean), v + (a - mean) * (a - mean)));
    if variance > 0.0 { covariance / variance } else { 0.0 }
}

/// [`rank_correlation`] with tied luminances sharing their mean rank, and 0 when either side has no spread. Without
/// colour to require, a JPEG may be flat (one grey for every pixel): [`rank_correlation`] ranks ties in pixel order,
/// so a flat JPEG of a scene whose pixels are stored in brightness order looks perfectly related.
pub(super) fn rank_correlation_ties(pairs: &[([f64; 3], [f64; 3])]) -> f64 {
    let ranks = |values: Vec<f64>| {
        let mut order: Vec<usize> = (0..values.len()).collect();
        order.sort_by(|a, b| values[*a].total_cmp(&values[*b]));
        let mut ranks = vec![0.0; values.len()];
        let mut start = 0;
        while start < order.len() {
            let mut end = start + 1;
            while end < order.len() && values[order[end]] == values[order[start]] {
                end += 1;
            }
            let mean = (start + end - 1) as f64 / 2.0;
            for &i in &order[start..end] {
                ranks[i] = mean;
            }
            start = end;
        }
        ranks
    };
    let scene = ranks(pairs.iter().map(|(x, _)| luma(*x)).collect());
    let jpeg = ranks(pairs.iter().map(|(_, y)| luma(*y)).collect());
    let mean = (pairs.len() as f64 - 1.0) / 2.0;
    let (covariance, scene_variance, jpeg_variance) = scene
        .iter()
        .zip(&jpeg)
        .fold((0.0, 0.0, 0.0), |(c, va, vb), (a, b)| (c + (a - mean) * (b - mean), va + (a - mean) * (a - mean), vb + (b - mean) * (b - mean)));
    if scene_variance > 0.0 && jpeg_variance > 0.0 { covariance / (scene_variance * jpeg_variance).sqrt() } else { 0.0 }
}

/// A partial look for a photo whose full look misses the acceptance gates (lens-corrected JPEGs of
/// compacts, dull or nearly colourless scenes): the tone curve by quantile matching, which needs
/// no pixel-exact registration and was the largest part of the neutral fallback's error (rendered
/// 9–22 L* too dark), the chroma curve (the fallback kept about a third of the camera's
/// colourfulness), and, when the scene has enough colour to learn one (the full look's condition),
/// the photo's own colour matrix at [`PARTIAL_MATRIX_WEIGHT`]. No hue/saturation table. Tried on
/// all pixels and then, like the full look, on the pixels away from edges; used only when it cuts
/// the held-out squared error to below [`MIN_IMPROVEMENT`] of the neutral fallback's, in linear
/// and in gamma-encoded display values, and when the JPEG shows the same picture
/// ([`PARTIAL_MIN_RANK_CORRELATION`]). There is no limit on its own error: it only has to be clearly
/// closer to the camera JPEG than what the photo would get otherwise.
///
/// `measured`: the colour of the camera model's measured spectral matrices, in the sensor proxy's space, when it has
/// them. The look then takes that colour instead of the generic one (no matrix of the photo's own): a scene whose
/// full look fails is one whose colour the photo can't teach, and the generic colour is furthest from the camera's
/// on the saturated light that makes it fail (the blue LED wall of a Canon EOS R50 photo came out blue-violet
/// where the camera rendered it magenta). The measured colour is tried on all pixels and away from edges first;
/// when neither passes, the generic colour is tried the same way, on the same pairs ([`partial_pairs`]).
///
/// When that fails, it is tried once more with the frame's bright, unclipped pixels in the tone fit
/// and in the held-out check ([`bright_tone_pairs`]). The fits leave out camera JPEG luminance 0.85
/// and up, where the camera bleaches colour; for tone alone those pixels are good evidence, and a
/// frame that is mostly bright overcast sky has too few midtones to fit a curve that matches its sky
/// (issue #631: a bird against cloud, 92% of the frame above the cut, 473 midtone pairs). Only a
/// photo that would otherwise get no look at all gets this one.
pub(super) fn fit_partial(sensor: &Rgb32f, reference: &Rgb32f, highlights: &FitContext, measured: Option<Mat3>) -> Option<CameraLook> {
    fit_partial_with(sensor, reference, highlights, true, measured)
}

/// [`fit_partial`], with `compare` false keeping the filtered curve's look whenever it passes, without the
/// original curve's look as a fallback or the held-out colour comparison.
pub(super) fn fit_partial_with(
    sensor: &Rgb32f,
    reference: &Rgb32f,
    highlights: &FitContext,
    compare: bool,
    measured: Option<Mat3>,
) -> Option<CameraLook> {
    const EDGE_LIMITS: [Option<f32>; 2] = [None, Some(EDGE_CONTRAST)];
    // the evidence of each attempt without the bright pairs and with them, at each edge limit
    let cache: [[OnceCell<Option<PartialPairs>>; 2]; 2] = Default::default();
    let attempt = |bright_tone: bool, measured: Option<Mat3>| {
        EDGE_LIMITS.into_iter().zip(&cache[usize::from(bright_tone)]).find_map(|(edge_limit, cell)| {
            let evidence = cell.get_or_init(|| partial_pairs(sensor, reference, edge_limit, highlights, bright_tone)).as_ref()?;
            fit_partial_on_pairs(sensor, reference, evidence, edge_limit, highlights, compare, measured)
        })
    };
    [false, true].into_iter().find_map(|bright_tone| measured.and_then(|m| attempt(bright_tone, Some(m))).or_else(|| attempt(bright_tone, None)))
}

/// The bright pairs [`fit_partial`]'s second attempt adds to its tone fit: camera JPEG luminance 0.85
/// and up, not clipped in the JPEG ([`jpeg_clipped`]: a clipped JPEG pixel only bounds the curve),
/// from `bright`, which has no clipped sensor pixels when the clipped ones were left out of the
/// proxy.
pub(super) fn bright_tone_pairs(bright: &[Pair], jpeg_space: Option<lightcraft_codecs::NamedSpace>) -> (Pairs, Vec<bool>) {
    let mut extra = Vec::new();
    // Keep one flag per original bright pair, even when an earlier pair was filtered out.
    let holdouts = bright
        .iter()
        .map(|pair| {
            if luma(pair.1) >= 0.85 && !jpeg_clipped(pair.1, jpeg_space) {
                let held = extra.len() % 3 == 0;
                extra.push(*pair);
                held
            } else {
                false
            }
        })
        .collect();
    (extra, holdouts)
}

/// Whether a camera JPEG pixel (linear Rec.2020) clips in its decoded source primaries.
/// Known spaces use their own matrix, including white-point adaptation. Unknown encodings keep
/// the conservative check of the usual camera sRGB and Adobe RGB spaces.
pub(super) fn jpeg_clipped(y: [f64; 3], jpeg_space: Option<NamedSpace>) -> bool {
    static SPACES: std::sync::OnceLock<[(NamedSpace, Mat3); NamedSpace::ALL.len()]> = std::sync::OnceLock::new();
    let spaces = SPACES.get_or_init(|| {
        NamedSpace::ALL.map(|name| {
            let rgb = name.rgb_space();
            let from_working = rgb.from_xyz().mul(&lightcraft_color::bradford(REC2020.white, rgb.white)).mul(&REC2020.to_xyz());
            (name, from_working)
        })
    });
    let clipped = |m: &Mat3| m.apply(y).iter().any(|v| *v >= 0.98);
    if let Some((_, matrix)) = jpeg_space.and_then(|name| spaces.iter().find(|(known, _)| *known == name)) {
        clipped(matrix)
    } else {
        spaces.iter().filter(|(name, _)| matches!(*name, NamedSpace::Srgb | NamedSpace::AdobeRgb)).any(|(_, matrix)| clipped(matrix))
    }
}

/// One attempt of [`fit_partial`] with its evidence taken from the sensor and the camera JPEG.
#[cfg(test)]
pub(super) fn fit_partial_on(
    sensor: &Rgb32f,
    reference: &Rgb32f,
    edge_limit: Option<f32>,
    highlights: &FitContext,
    compare: bool,
    bright_tone: bool,
    measured: Option<Mat3>,
) -> Option<CameraLook> {
    let evidence = partial_pairs(sensor, reference, edge_limit, highlights, bright_tone)?;
    fit_partial_on_pairs(sensor, reference, &evidence, edge_limit, highlights, compare, measured)
}

/// The part of a [`fit_partial`] attempt that doesn't depend on its colour.
struct PartialPairs {
    pairs: Pairs,
    bright: Pairs,
    /// The bright pairs of the second attempt ([`bright_tone_pairs`]; none in the first) and the chroma holdouts they bring.
    extra: Pairs,
    chroma_holdouts: Vec<bool>,
    /// Whether this is the second attempt, with the bright pairs.
    bright_tone: bool,
    /// Whether the scene has enough colour to learn a matrix from.
    colourful: bool,
}

/// The preview pairs of a [`fit_partial`] look within `edge_limit`, or `None` when there are too few or the JPEG
/// doesn't show the same picture.
fn partial_pairs(sensor: &Rgb32f, reference: &Rgb32f, edge_limit: Option<f32>, highlights: &FitContext, bright_tone: bool) -> Option<PartialPairs> {
    // as for a known colour model: enough signal for the tone, but no monochrome reference
    let (pairs, bright) = collect_pairs(sensor, reference, 0.005, edge_limit, false)?;
    let (extra, chroma_holdouts) = if bright_tone { bright_tone_pairs(&bright, highlights.jpeg_space) } else { (Vec::new(), Vec::new()) };
    // every third bright pair is held out of tone training, so three leave two that train it
    if bright_tone && extra.len() < 3 {
        return None;
    }
    let related = rank_correlation(&pairs);
    if related < PARTIAL_MIN_RANK_CORRELATION {
        if lightcraft_pipeline::profiling() {
            eprintln!("[profile] camera look partial: luminance rank correlation {related:.3}, not the same picture");
        }
        return None;
    }
    let spread = |y: &[f64; 3]| y.iter().copied().fold(f64::NEG_INFINITY, f64::max) - y.iter().copied().fold(f64::INFINITY, f64::min);
    let colourful = pairs.iter().filter(|(_, y)| spread(y) > 0.05).count() >= pairs.len() / 20;
    Some(PartialPairs { pairs, bright, extra, chroma_holdouts, bright_tone, colourful })
}

fn fit_partial_on_pairs(
    sensor: &Rgb32f,
    reference: &Rgb32f,
    evidence: &PartialPairs,
    edge_limit: Option<f32>,
    highlights: &FitContext,
    compare: bool,
    measured: Option<Mat3>,
) -> Option<CameraLook> {
    let PartialPairs { pairs, bright, extra, colourful, .. } = evidence;
    let damped = |own: Mat3| {
        Mat3(std::array::from_fn(|r| {
            std::array::from_fn(|c| Mat3::IDENTITY.0[r][c] + PARTIAL_MATRIX_WEIGHT * (own.0[r][c] - Mat3::IDENTITY.0[r][c]))
        }))
    };
    let matrix = match measured {
        Some(measured) => measured,
        None => colourful.then(|| fit_matrix(pairs, highlights.policy)).flatten().map_or(Mat3::IDENTITY, damped),
    };
    let extras = ToneExtras { tone_only: extra, dark_midtones: false };
    let (selected, original) = fit_tone_choices(ToneFit::Quantile, pairs, extras, sensor, reference, edge_limit, |x| matrix.apply(x))?;
    let finish = |tone| finish_partial(matrix, tone, evidence, edge_limit, highlights, measured.is_some());
    let selected = finish(selected);
    if !compare {
        return selected;
    }
    let Some(original) = original else { return selected };
    let Some(original) = finish(original) else { return selected };
    let Some(selected) = selected else { return Some(original) };
    // A partial look is admitted by its colour and tone together. A better tone alone can
    // still give worse colours after fitting chroma, particularly with an identity matrix.
    let old_map = ToneMap::camera(&original.tone, 0.0, 0.0, 0.0);
    let new_map = ToneMap::camera(&selected.tone, 0.0, 0.0, 0.0);
    let mut midtone_index = 0;
    let (mut before, mut after, mut held) = (0.0, 0.0, 0);
    // Every midtone is in bright. Match the independent splits used to train tone/matrix
    // and chroma: a midtone held by only one fit may have trained the other.
    for (bright_index, (input, target)) in bright.iter().enumerate() {
        if !colour_pair(input.map(|v| v as f32), target.map(|v| v as f32)) {
            continue;
        }
        let shared = midtone_index % 3 == 0 && bright_index % 3 == 0;
        midtone_index += 1;
        if !shared || hue_saturation(*target).is_some_and(|(_, saturation)| saturation > 0.9) {
            continue;
        }
        let scene = matrix.apply(*input);
        let error = |map: &ToneMap| {
            displayed(scene, map).into_iter().zip(target).map(|(v, t)| (v.max(0.0).powf(1.0 / 2.2) - t.powf(1.0 / 2.2)).powi(2)).sum::<f64>()
        };
        before += error(&old_map);
        after += error(&new_map);
        held += 1;
    }
    let filtered = held >= MIN_TONE_HOLDOUTS && after <= before;
    if lightcraft_pipeline::profiling() {
        eprintln!(
            "[profile] partial camera look: {held} shared less-saturated RGB holdouts, display squared error {before:.5} -> {after:.5}, filtered {filtered}"
        );
    }
    Some(if filtered { selected } else { original })
}

/// A partial look completed with `tone`: chroma fitted, highlights checked, held-out error measured. The `evidence`
/// of the second attempt holds the bright pairs and the chroma holdouts they bring. `measured`: whether `matrix` is
/// the model's measured colour (for the profile output).
fn finish_partial(
    matrix: Mat3,
    tone: CameraTone,
    evidence: &PartialPairs,
    edge_limit: Option<f32>,
    highlights: &FitContext,
    measured: bool,
) -> Option<CameraLook> {
    let PartialPairs { pairs, bright, extra, chroma_holdouts, bright_tone, .. } = evidence;
    let bright_tone = *bright_tone;
    let mut look = CameraLook { matrix, tone, hue_sat: None };
    if let Some(tone) = fit_chroma_excluding(bright, &look, chroma_holdouts) {
        look.tone = tone;
    }
    let (tone, neutral) = (ToneMap::camera(&look.tone, 0.0, 0.0, 0.0), ToneMap::new(0.0, 0.0, 0.0));
    let kept = if bright_tone {
        let colour = |x: [f64; 3]| matrix.apply(x);
        keeps_highlights(&look.tone, highlights, colour) && keeps(&look.tone, highlights, &highlights.clipped, colour)
    } else {
        highlights_hold(&look.tone, highlights, |x| matrix.apply(x))
    };
    if !kept {
        return None;
    }
    let encoded = |v: f64| v.max(0.0).powf(1.0 / 2.2);
    let (mut before, mut after, mut before_encoded, mut after_encoded, mut samples) = (0.0, 0.0, 0.0, 0.0, 0);
    // the held-out midtones alone (gamma-encoded): the second attempt mustn't buy its sky with them
    let (mut mid_before, mut mid_after, mut mid_samples) = (0.0, 0.0, 0usize);
    let midtones = pairs.len().div_ceil(3);
    for (n, (x, target)) in pairs.iter().step_by(3).chain(extra.iter().step_by(3)).enumerate() {
        let (fallback, partial) = (displayed(*x, &neutral), displayed(matrix.apply(*x), &tone));
        for c in 0..3 {
            before += (fallback[c] - target[c]).powi(2);
            after += (partial[c] - target[c]).powi(2);
            let (b, a) = ((encoded(fallback[c]) - encoded(target[c])).powi(2), (encoded(partial[c]) - encoded(target[c])).powi(2));
            before_encoded += b;
            after_encoded += a;
            samples += 1;
            if n < midtones {
                (mid_before, mid_after, mid_samples) = (mid_before + b, mid_after + a, mid_samples + 1);
            }
        }
    }
    if lightcraft_pipeline::profiling() {
        eprintln!(
            "[profile] camera look partial (tone{}{}{}) holdout RMS {:.5} -> {:.5} ({samples} channels{})",
            if bright_tone { " with bright pairs" } else { "" },
            if look.tone.chroma().iter().any(|k| *k != 1.0) { ", chroma" } else { "" },
            if measured {
                ", measured colour"
            } else if matrix != Mat3::IDENTITY {
                ", damped matrix"
            } else {
                ""
            },
            (before / samples.max(1) as f64).sqrt(),
            (after / samples.max(1) as f64).sqrt(),
            if edge_limit.is_some() { ", away from edges" } else { "" }
        );
    }
    let better =
        after.is_finite() && after_encoded.is_finite() && after < before * MIN_IMPROVEMENT && after_encoded < before_encoded * MIN_IMPROVEMENT;
    let rms = |e: f64| (e / mid_samples.max(1) as f64).sqrt();
    let midtones_kept = !bright_tone || rms(mid_after) <= rms(mid_before) + MAX_MIDTONE_LOSS;
    if bright_tone && lightcraft_pipeline::profiling() {
        eprintln!("[profile] camera look partial with bright pairs: midtones (encoded) RMS {:.5} -> {:.5}", rms(mid_before), rms(mid_after));
    }
    (samples > 0 && better && midtones_kept).then_some(look)
}

/// How much further from the camera JPEG than the neutral fallback (gamma-encoded RMS over the
/// held-out midtones) [`fit_partial`]'s second attempt may leave them: its bright pairs can make the
/// sky alone meet the gates, and the midtones must not pay for it. A small allowance, not none,
/// because on a frame the fallback already renders right in the midtones a curve through the sky
/// moves them a little.
pub(super) const MAX_MIDTONE_LOSS: f64 = 0.02;
