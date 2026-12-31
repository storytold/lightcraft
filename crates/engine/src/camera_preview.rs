//! Estimate the starting look of a raw without a camera colour matrix (Sony ARW, Nikon NEF, Panasonic
//! RW2, Fujifilm RAF, Canon CR2/CR3, Pentax PEF, Samsung SRW, Olympus ORF) from its own JPEG. Colour and luminance are fitted separately; the JPEG supplies correspondences only,
//! never output pixels or a replacement for RAW editing.
//! A global matrix can't follow the camera's hue-dependent rendering (the best matrix rendered a
//! lime shirt olive that the camera kept lime): a hue/saturation table fitted to the residuals
//! (applied like a DNG `ProfileHueSatMap`) corrects that when it also improves the held-out pixels.
use lightcraft_color::{D50, D65, Mat3, REC2020, Xy, bradford, luminance_2020};
use lightcraft_pipeline::tone::{CameraTone, ToneMap};
use lightcraft_raster::{
    Rgb32f,
    resample::{Filter, fit, resize},
};
use lightcraft_raw::{
    ColorData, RawFormat, RawImage,
    color::CameraTransform,
    profile::{HsvTable, ProfileLook, ToneCurve},
};

mod colour;
mod hue_sat;
mod look_fit;
mod mono;
mod pairs;
pub(crate) use pairs::plausible_matrix;
mod proxy;
mod tone;

#[cfg(test)]
pub(crate) use colour::{PROFILE_PROXY, dng_colour, dng_tone_eligible, starting_colour};
#[cfg(test)]
use colour::{PROXY, starting_colour_at, starting_colour_with};
pub(crate) use colour::{
    correspondence_correction, file_local_look, starting_colour_at_file_gain, starting_colour_for_photo, starting_colour_tags, with_starting_colour,
};
#[cfg(test)]
use hue_sat::{fit_hue_sat, hue_saturation};
// the table is applied in the finishing stage too (camera looks), so it lives in the pipeline
pub(crate) use lightcraft_pipeline::hue_sat::HueSat;
#[cfg(test)]
use look_fit::{
    FIT_PREVIEW_MAX_PIXELS, ProxyFrame, SENSOR_CLIP, at_most, camera_vignetting_amount, clips_more, correct_vignetting, fit_dng_tone, fit_look,
    fit_look_with, fit_preview, fit_preview_with, measured_colour, sony_dro_off_tone, vignetting_gains, with_dro_off_tone, with_pooled_tone,
    with_profile_colour, without_clipped,
};
#[cfg(test)]
use mono::{fit_dark_tone, fit_tone_only, monochrome, monochrome_look, to_prophoto};
#[cfg(test)]
use pairs::{
    Attempt, FitPolicy, Pairs, TONE_FITS, ToneExtras, collect_pairs, colour_pair, displayed, fit_attempt, fit_pairs, fit_pairs_ordered,
    fit_pairs_with, fit_partial, fit_partial_on, fit_partial_with, fit_tone_choices, fit_tone_with_shadows, jpeg_clipped, luma,
    rank_correlation_ties, search_ordered,
};
#[cfg(test)]
pub(crate) use proxy::LensGeometry;
#[cfg(test)]
use proxy::{
    Cr3Framing, MIN_PREVIEW_FRACTION, THIN_TOLERANCE, alignment, estimate_cr3_framing, extend_tone, extend_tone_with_toe, into_lens_geometry,
    proxies, reference_at, samples_from_proxies, sensor_proxy, structure_agrees,
};
pub(crate) use proxy::{fit_profile, fit_profile_tone, lens_geometry, profile_samples};
#[cfg(test)]
use tone::{FitContext, ToneFit, extend_toe, fit_tone, fit_tone_conditional, highlights};

/// The version of the camera-look fit: how a raw's colour matrix, hue/saturation table and tone
/// and chroma curves are chosen. Smart previews record it in their header (`look_version`), because
/// they keep the curve and the colour the fit produced; one written by an older version is rebuilt
/// from its original when that is online, and kept as it is while it is offline.
///
/// **Bump this whenever a change makes the fit give a different result for the same file** (the
/// fit, its gates, the fallbacks, the camera profiles' effect on it). Do not bump it for changes
/// that leave the fitted look alone. `RENDER_CACHE_VERSION` covers renders; this covers proxies.
///
/// 1: the fit as of #499's follow-up; 2: Sony DRO (tone curve lowered to Sony's curve without DRO)
/// and the ILCE-7CR profile (#528, #583, #568, #616); 3: the camera JPEG read in the colour space the raw's EXIF
/// states, for every make (#778).
/// 4: a tone curve from black-and-white camera JPEGs (#577).
/// 5: dark JPEG luminance pairs for the camera toe (#1307).
/// 6: the ILCA-99M2 profile.
/// 7: the sensor proxy follows the file's lens warp when the camera JPEG is lens-corrected.
/// 8: the bundled NIKON Z 6_2 profile.
/// 9: the bundled NIKON Z 8 and NIKON D5300 profiles.
/// 10: DNG tone fit for profiles with a look table and for 1024 px (Lightroom) previews.
/// 12: tone curves of low-contrast scenes (range limit 1.2, with the bright-area check for curves under 1.5, #699);
/// a tone-only fallback for near-black scenes with too few colour pairs (#1587); DNG tone fitting uses a
/// lens-corrected proxy when the file carries lens opcodes; validated A7CR distortion, including the lens data
/// stored with each smart preview.
/// 13: tone curves no steeper than a log-log slope of 4 between knots (#1904).
/// 13: the Canon CR3/CR2 camera JPEG read in the colour space of the Canon maker note (#2654).
/// 13: the sensor proxy of every per-file fit gets the embedded vignetting correction the render applies (Fujifilm
/// RAF; other makes with a lens database), so the render no longer applies it twice, at the position a lens warp samples;
/// the warped candidate's alignment leaves out the pixels outside the sensor instead of reading them as black.
/// 14: bundled camera profiles also match the Nikon model spellings that differ in case, spacing or the Z8 alias,
/// so previews made without the profile are rebuilt.
/// 15: a photo no look fits keeps its camera profile's colour instead of the neutral fallback.
/// 16: a camera profile's pooled tone curve continues a photo's own past what its JPEG showed.
/// 17: only a look with the profile's colour continues along its pooled tone curve.
/// 18: continuing a photo's curve keeps it as it was where its JPEG taught it (`thinned_knots`).
/// 26: a lens database's vignetting correction reaches the sensor proxy only in the share the camera JPEG shows
/// (`camera_vignetting_amount`, ranked within chromaticity classes), not whole: JPEGs that show less of it fitted looks too
/// dark, with skewed colour. The same for a DNG's tone fit; a CR3 proxy gets the gain where its framed pixels come from.
/// 27: geometry-gated external lens and camera framing for JPEG calibration correspondences.
/// 28: a fitted matrix whose rows aren't led by their own channel is refused (#3973).
/// 29: resolved lens geometry can align CR3 camera-JPEG colour and tone samples against the existing framing fallback.
/// 30: the bundled NIKON D780, D750 and D90 profiles.
/// 31: the conditional-median tone fallback is refused when its pooling holds more than half a stop of the scene at
/// one level (`tone::MAX_POOLED_STOPS`).
/// 32: a look fitted to the camera JPEG is fitted and rendered at unit gain, without the file's baseline exposure on
/// it (a Fujifilm RAF's `RawExposureBias`, +0.72 EV on an X-T50), so the fit keeps the brightest unclipped pixels.
/// 33: a fitted matrix that tints grey by more than MAX_NEUTRAL_TINT is refitted with the smallest neutral anchor that brings grey back (#5230).
/// 34: allow a well-measured minority colour to determine the per-photo matrix (#4972).
/// 35: older Nikon NEFs (D70) are fitted with the as-shot white balance the decoder now reads (#6035).
/// 36: highly saturated camera JPEG pixels can be left out of the per-photo tone fit (#4898).
/// 37: retry the partial look with unclipped bright pairs (#631). Check clipping in the decoded JPEG's colour space
/// and keep the retry's holdouts out of chroma training.
/// 38: a partial look of a model with measured spectral matrices and no camera profile takes their colour instead of
/// the generic one, and keeps the generic partial look when that misses the gates.
/// 39: fitted Sony A7 IV, A7R V and A7C II M/S looks account for the baked-in white balance (#4078).
/// 40: DNG previews that may show embedded develop edits are skipped for tone and chroma fitting (#4197).
/// 41: a fit that needs the grey anchor is refused when channels cancel too strongly in it (#6584).
/// 42: RX1RM3 downsized YCbCr fits use the remaining white-balance gains.
/// 43: continue convex shadow toes below `knot[0]` (`extend_toe`), include dark shadow samples in
/// `assets/camera-tone/sony-dro-off.json`, and prepend lower DRO-off toe knots in `dro_off`.
pub const LOOK_VERSION: u32 = 43;

#[derive(Clone, Debug)]
pub(crate) struct CameraLook {
    pub matrix: Mat3,
    pub tone: CameraTone,
    /// Hue/saturation correction after `matrix`, in linear ProPhoto RGB (DNG `ProfileHueSatMap`).
    pub hue_sat: Option<HsvTable>,
    /// The original 32-knot tone curve fitted to the photo's JPEG before [`tone::extend_toe`] or
    /// [`proxy::extend_tone`] thinned interior knots, when either altered `tone`. Subsequent curve
    /// extensions thin once against this curve instead of compounding drift across passes.
    pub(super) fitted_tone: Option<CameraTone>,
}

#[cfg(test)]
mod tests;
