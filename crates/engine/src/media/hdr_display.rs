//! HDR display (LR-VIEW-HDR-DISPLAY): an HDR edit's loupe job on an HDR window also renders the
//! HDR rendition ([`OutputDepth::F32Hdr`] in sRGB primaries: display-linear, SDR white = 1) into
//! [`Rendered::deep`](lightcraft_pipeline::Rendered::deep), next to the usual 8-bit SDR rendition
//! the histogram, overlays and previews use. The window paints it (`lightcraft-hdr-display`).

use lightcraft_pipeline::{DeepImage, DeepSamples, OutputDepth, RenderRequest};
use lightcraft_raster::Rgb32f;

use super::render::{RenderJob, develop_reporting};
use super::{Arc, DevelopSettings, SourceInfo, StageCache};

impl RenderJob {
    /// For an HDR display: an HDR edit's job also renders its HDR rendition into
    /// [`Rendered::deep`](lightcraft_pipeline::Rendered::deep). Gets its own result key and never
    /// comes from the rendered-thumbnail cache (which has no HDR). Left alone for SDR edits,
    /// overlays, proofs, windows and high-bit-depth requests (those draw the 8-bit image). A
    /// [draft](Self::draft) carries one only where the GPU renders it: on the CPU it would slow
    /// every draft 3–5×, so there a drag shows SDR until it ends.
    pub fn with_hdr_display(mut self, on: bool) -> Self {
        let enabled = on && self.supports_hdr_display();
        if self.hdr_display != enabled {
            self.hdr_display = enabled;
            self.key ^= 0x5851_f42d_4c95_7f2d;
            if enabled {
                self.cache = None;
            }
        }
        self
    }

    pub(super) fn supports_hdr_display(&self) -> bool {
        self.request.window.is_none()
            && self.request.depth == OutputDepth::U8
            && view_paints_hdr(&self.settings, self.request.overlay, self.request.proof)
    }
}

/// Whether a loupe view of `settings` with this `overlay` and soft `proof` shows the HDR
/// rendition on an HDR display ([`RenderJob::with_hdr_display`]): an HDR edit with no overlay or
/// proof. Other views show the 8-bit image, so the loupe can draw its 8-bit windows over them.
pub fn view_paints_hdr(settings: &DevelopSettings, overlay: lightcraft_pipeline::Overlay, proof: Option<lightcraft_pipeline::Proof>) -> bool {
    settings.hdr.enabled && overlay == lightcraft_pipeline::Overlay::None && proof.is_none()
}

/// The HDR rendition of a drag's draft: on the GPU or not at all (see [`RenderJob::with_hdr_display`]).
pub(super) fn draft_rendition(
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    settings: &DevelopSettings,
    req: &RenderRequest,
    stages: Option<&StageCache>,
) -> Option<DeepImage> {
    if !lightcraft_gpu::ready() {
        return None;
    }
    lightcraft_gpu::try_render(src, info, settings, &hdr_request(req), stages).ok()?.deep
}

fn hdr_request(req: &RenderRequest) -> RenderRequest {
    RenderRequest {
        depth: OutputDepth::F32Hdr,
        space: lightcraft_pipeline::OutputSpace::Srgb,
        overlay: lightcraft_pipeline::Overlay::None,
        proof: None,
        display: None,
        ..*req
    }
}

/// Render the HDR edit with the same GPU policy as its SDR rendition. Each has its own
/// exposure settings. Only the SDR pass needs the preview histogram.
pub(super) fn rendition(
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    settings: &DevelopSettings,
    req: &RenderRequest,
    stages: Option<&StageCache>,
    fit: Option<(usize, usize)>,
    gpu: bool,
) -> (Option<DeepImage>, Option<String>) {
    let request = hdr_request(req);
    let (rendered, fallback) = develop_reporting(src, info, settings, &request, stages, gpu);
    let deep = rendered.deep.map(|deep| match fit {
        Some((fw, fh)) if deep.width > fw.max(1) || deep.height > fh.max(1) => fit_deep(deep, fw, fh, settings.hdr.peak()),
        _ => deep,
    });
    (deep, fallback)
}

/// `deep` (float RGB) shrunk to fit `max_w × max_h` with the Lanczos filter the 8-bit image gets
/// ([`super::fit_for_display`]); ringing stays within the edit’s luminance range. Anything that is not
/// consistent float RGB is returned as it is.
fn fit_deep(deep: DeepImage, max_w: usize, max_h: usize, peak: f32) -> DeepImage {
    use lightcraft_raster::resample::{Filter, fit};
    let DeepSamples::F32(rgb) = &deep.samples else { return deep };
    let Some(n) = deep.width.checked_mul(deep.height) else { return deep };
    let (px, _) = rgb.as_chunks::<3>();
    let Some(px) = px.get(..n).filter(|_| n > 0) else { return deep };
    let img = Rgb32f { width: deep.width, height: deep.height, data: px.to_vec() };
    let small = fit(&img, max_w.max(1), max_h.max(1), Filter::Lanczos3);
    let samples = DeepSamples::F32(small.data.iter().flat_map(|p| p.map(|v| if v.is_finite() { v.clamp(0.0, peak) } else { 0.0 })).collect());
    DeepImage { width: small.width, height: small.height, space: deep.space, samples }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_pipeline::OutputSpace;

    #[test]
    fn a_display_fit_shrinks_the_hdr_rendition_like_the_image() {
        let deep = DeepImage { width: 8, height: 4, space: OutputSpace::Srgb, samples: DeepSamples::F32(vec![2.5; 8 * 4 * 3]) };
        let small = fit_deep(deep, 4, 4, 4.0);
        assert_eq!((small.width, small.height), (4, 2));
        let DeepSamples::F32(v) = &small.samples else { panic!("float samples") };
        assert_eq!(v.len(), 4 * 2 * 3);
        assert!(v.iter().all(|x| (x - 2.5).abs() < 1e-3), "{v:?}");
    }

    #[test]
    fn a_fitted_high_contrast_edge_stays_within_the_hdr_edits_peak() {
        let rgb = (0..32).flat_map(|x| [if x < 16 { 0.0 } else { 4.0 }; 3]).collect();
        let deep = DeepImage { width: 32, height: 1, space: OutputSpace::Srgb, samples: DeepSamples::F32(rgb) };
        let small = fit_deep(deep, 16, 1, 4.0);
        let DeepSamples::F32(samples) = small.samples else { panic!("float samples") };
        assert!(samples.iter().all(|v| (0.0..=4.0).contains(v)), "{samples:?}");
        assert!(samples.contains(&4.0));
    }

    #[test]
    fn inconsistent_renditions_are_left_alone() {
        let short = DeepImage { width: 8, height: 4, space: OutputSpace::Srgb, samples: DeepSamples::F32(vec![1.0; 5]) };
        let kept = fit_deep(short, 4, 4, 4.0);
        assert_eq!((kept.width, kept.height), (8, 4));
        let empty = DeepImage { width: 0, height: 4, space: OutputSpace::Srgb, samples: DeepSamples::F32(vec![]) };
        assert_eq!(fit_deep(empty, 4, 4, 4.0).width, 0);
    }
}
