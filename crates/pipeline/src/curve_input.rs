//! Diagnostic samples at the selected Tone Curve's input, where the photo's process applies its curves (the
//! preview's encoded output up to V17, the curve stage from V18).
//!
//! The normal renderer is unchanged. A small, separate render shares its spatial stages and
//! per-pixel code, stopping before the selected curve and everything that follows it.

use lightcraft_develop::{DevelopSettings, Process, ToneCurve};
use lightcraft_raster::{Histogram, Rgb32f, Rgba8};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::finish::{FinishParams, FinishParamsInput};
use crate::{RenderRequest, Rendered, SourceInfo, StageCache};

/// Maximum long edge of the diagnostic render. The UI starts from a thumbnail-level source.
pub const EDGE: usize = 256;

/// The curve whose input is sampled. RGB curves are independent and share the same predecessor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CurveInput {
    Parametric,
    Master,
    Red,
    Green,
    Blue,
}

impl CurveInput {
    /// Only curves before this one, in the renderer's order: parametric, master, RGB.
    /// Call after profile expansion when evaluating pixels: a profile can contribute to curves.
    pub fn predecessors(self, curve: &ToneCurve) -> ToneCurve {
        if self == Self::Parametric {
            return ToneCurve::default();
        }
        let mut c = curve.clone();
        if self == Self::Master {
            c.master.clear();
        }
        c.red.clear();
        c.green.clear();
        c.blue.clear();
        c.refine_saturation = 100.0;
        c
    }

    /// Settings identity for this diagnostic. The selected curve, its successors, Refine
    /// Saturation and grain cannot affect its input. Retain the profile: its upstream look can.
    pub fn settings_key(self, settings: &DevelopSettings) -> u64 {
        let mut s = settings.clone();
        s.curve = self.predecessors(&s.curve);
        s.grain = Default::default();
        if s.process.process() >= lightcraft_develop::Process::V18 {
            // sampled right after the curve stage: the colour tools and the vignette come later (review on #4076);
            // from V22 the mixer stays, it runs before the curve stage
            // (from V41 a raw's Vibrance runs before the tone map, so the sample depends on it)
            let vibrance = if s.process.process() >= Process::V41 { s.color.vibrance } else { 0.0 };
            s.color = lightcraft_develop::ColorAdj { vibrance, ..Default::default() };
            s.grading = Default::default();
            s.vignette = Default::default();
            if s.process.process() < lightcraft_develop::Process::V22 {
                s.mixer = Default::default();
            }
        }
        s.hash64()
    }
}

/// Sample the whole cropped frame, at most [`EDGE`] pixels per edge. A zoom window is deliberately
/// ignored: panning does not change the photo's tonal distribution. No diagnostic overlays.
///
/// Where the sample is taken depends on the process. Up to V17 the curves act on the output: the
/// sample uses the request's rendition and output primaries (including display/proof transforms),
/// and `luma` weighs by the output's luminance (`out_luma`). From V18 they act at the curve stage:
/// the sample is sRGB-encoded linear ProPhoto RGB right after it, before the colour tools, with no
/// gamut map or display transform, and `luma` weighs by ProPhoto's luminance
/// ([`crate::light_v3::PRO_Y`]). `Rendered::image` holds the same values as 8-bit pixels; read it as
/// ProPhoto under V18 (the targeted Tone Curve tool does), never as a displayable picture.
///
/// The histogram is binned from floats, before quantization. For Master/Parametric, `luma` is a
/// luminance summary (the actual curves act on each RGB component). Values outside 0..1 and
/// nonfinite values are not plotted.
/// An 8-bit preview request of an HDR edit uses its SDR rendition, like the main preview.
///
/// Fails when a visible brush mask is over its dab budget at this diagnostic's own size and crop
/// ([`crate::check_brush_budget`]): mask preparation would drop the later strokes, and the caller
/// would show a sample of the wrong mask as the curve's input.
pub fn render(
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    settings: &DevelopSettings,
    request: &RenderRequest,
    cache: Option<&StageCache>,
    input: CurveInput,
) -> Result<Rendered, String> {
    let request = RenderRequest {
        max_w: request.max_w.clamp(1, EDGE),
        max_h: request.max_h.clamp(1, EDGE),
        window: None,
        overlay: crate::Overlay::None,
        ..*request
    };
    crate::check_brush_budget(src, info, settings, &request)?;
    Ok(crate::render_impl(crate::Src::Shared(src), info, settings, &request, cache, Some(input)))
}

pub(crate) fn finish(p: &crate::Prepared, plan: &crate::Plan<'_>, info: &SourceInfo, request: &RenderRequest, input: CurveInput) -> Rendered {
    let settings = &*plan.settings;
    let (w, h) = (p.img.width, p.img.height);
    let mut fp = FinishParams::new(FinishParamsInput {
        settings,
        frame: &plan.frame,
        info,
        image_size: (w, h),
        px_per_long: p.px_per_long,
        air_pre: p.air,
        hs_range: p.hs_range.clone(),
        space: request.space,
        draft: request.quality == crate::Quality::Draft,
        profile_look_applied: plan.profile_look_applied,
    });
    fp.proof = request.proof.map(|proof| proof.params(request.space));
    if let Some(display) = &request.display {
        fp.for_display(display, request.proof);
    }
    // only the predecessors, wherever the process applies its curves (encoded output, or V18's curve stage)
    let predecessors = DevelopSettings { curve: input.predecessors(&settings.curve), ..settings.clone() };
    fp.curves = if settings.process.process() < Process::V18 { crate::finish::curve_luts(&predecessors.curve) } else { None };
    fp.curve_stage = crate::finish::curve_stage_for(&predecessors, fp.proraw.is_some());
    // V18's curves read sRGB-encoded linear ProPhoto after the tone map: sample there, not after the colour tools
    fp.sample_at_curve_stage = settings.process.process() >= Process::V18;
    fp.refine_sat = 1.0;
    // the samples, and the 8-bit pixels as `finish` dithers them at the same place in the output
    let samples = crate::finish::finish_with(p, &fp, false, crate::finish::Stop::Curve, |x, y, e| {
        let d = crate::finish::bayer_dither_offset(x, y);
        (e, [crate::finish::enc(e[0], d), crate::finish::enc(e[1], d), crate::finish::enc(e[2], d), 255])
    });
    let (samples, data): (Vec<[f32; 3]>, Vec<[u8; 4]>) = samples.into_iter().unzip();
    let weights = if fp.sample_at_curve_stage { crate::light_v3::PRO_Y } else { fp.out_luma };
    let histogram = of_encoded(&samples, weights);
    let image = Rgba8 { width: w, height: h, data };
    Rendered { image, histogram, deep: None, alpha: None }
}

fn of_encoded(samples: &[[f32; 3]], weights: [f32; 3]) -> Histogram {
    let mut h = Histogram { r: vec![0; 256], g: vec![0; 256], b: vec![0; 256], luma: vec![0; 256], total: 0, hdr: None, hdr_union: None };
    for &[r, g, b] in samples.iter().take(EDGE * EDGE) {
        let y = r * weights[0] + g * weights[1] + b * weights[2];
        for (bins, value) in [(&mut h.r, r), (&mut h.g, g), (&mut h.b, b), (&mut h.luma, y)] {
            if value.is_finite()
                && (0.0..=1.0).contains(&value)
                && let Some(count) = bins.get_mut((value * 255.0 + 0.5) as usize)
            {
                *count += 1;
            }
        }
        h.total += 1;
    }
    h
}

#[cfg(test)]
#[path = "curve_input_tests.rs"]
mod tests;
