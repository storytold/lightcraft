//! HDR display of the loupe (LR-VIEW-HDR-DISPLAY): on a window whose surface is HDR (scRGB:
//! 1.0 = SDR white, brighter above), an HDR edit's loupe render also carries its HDR rendition
//! ([`HdrPixels`]), and the host paints it through an [`HdrPresenter`] instead of the 8-bit SDR
//! rendition. The presenter belongs to the host's renderer (`lightcraft-hdr-display` in the desktop
//! app); this crate stays renderer-agnostic, and without a presenter nothing changes.

use std::sync::Arc;

/// A display-linear sRGB texture ready for upload. Reference white is 1.0.
#[derive(Debug, PartialEq)]
pub struct HdrPixels {
    /// The render request ID. A fresh render of the same edit needs a fresh texture upload.
    pub key: u64,
    pub width: usize,
    pub height: usize,
    rgba: Vec<u8>,
}

impl HdrPixels {
    /// Pack the worker's float rendition as opaque, little-endian RGBA16F.
    pub fn of(request_id: u64, deep: lightcraft_pipeline::DeepImage) -> Option<Self> {
        let lightcraft_pipeline::DeepSamples::F32(rgb) = deep.samples else { return None };
        let n = deep.width.checked_mul(deep.height)?;
        if n == 0 {
            return None;
        }
        let samples = rgb.get(..n.checked_mul(3)?)?;
        let mut rgba = Vec::with_capacity(n.checked_mul(8)?);
        for pixel in samples.as_chunks::<3>().0 {
            for sample in pixel {
                rgba.extend_from_slice(&f16_bits(*sample).to_le_bytes());
            }
            rgba.extend_from_slice(&0x3c00u16.to_le_bytes());
        }
        Some(Self { key: request_id, width: deep.width, height: deep.height, rgba })
    }

    pub fn rgba_f16(&self) -> &[u8] {
        &self.rgba
    }

    pub fn bytes(&self) -> usize {
        self.rgba.len()
    }
}

/// An `f32` as an IEEE half float (round to nearest even; NaN and negatives become 0, values
/// beyond the half range its largest finite value: HDR pixels are finite and non-negative).
fn f16_bits(v: f32) -> u16 {
    if v.is_nan() || v <= 0.0 {
        return 0;
    }
    if v >= 65504.0 {
        return 0x7bff;
    }
    let bits = v.to_bits();
    let exp = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    let mant = bits & 0x7f_ffff;
    if exp <= 0 {
        // subnormal half (or zero)
        if exp < -10 {
            return 0;
        }
        // Include every discarded bit when the hidden leading one shifts into the fraction.
        let significand = mant | 0x80_0000;
        let shift = 14 - exp;
        let half = significand >> shift;
        let rest = significand & ((1 << shift) - 1);
        let halfway = 1 << (shift - 1);
        let round = u32::from(rest > halfway || (rest == halfway && half & 1 == 1));
        return (half + round) as u16;
    }
    let half = ((exp as u32) << 10) | (mant >> 13);
    let rest = mant & 0x1fff;
    let round = u32::from(rest > 0x1000 || (rest == 0x1000 && half & 1 == 1));
    (half + round).min(0x7bff) as u16
}

/// Paints HDR pixels into an HDR window (implemented by the host's renderer).
pub trait HdrPresenter {
    /// Whether the configured surface uses a system-managed HDR color space, even at SDR brightness.
    fn has_hdr_surface(&self) -> bool {
        true // Presenters tied to a fixed HDR surface need no update.
    }

    /// Current peak relative to SDR white on the screen showing the preview.
    fn headroom(&self) -> Option<f32>;

    /// Queue the photo in `rect`. Return false if the photo cannot be drawn and needs the SDR fallback.
    fn paint(&self, painter: &egui::Painter, rect: egui::Rect, pixels: &Arc<HdrPixels>) -> bool;

    /// [`Self::paint`], showing each magnified pixel as a block instead of blending it with its
    /// neighbours. A presenter without that sampling blends.
    fn paint_pixel_grid(&self, painter: &egui::Painter, rect: egui::Rect, pixels: &Arc<HdrPixels>) -> bool {
        self.paint(painter, rect, pixels)
    }
}

impl crate::LightcraftApp {
    pub(crate) fn hdr_headroom(&self) -> Option<f32> {
        self.hdr_presenter.as_ref()?.headroom()
    }

    pub(crate) fn hdr_active(&self) -> bool {
        self.hdr_headroom().is_some_and(|h| h > 1.0)
    }

    /// Paint the HDR rendition of `slot`'s texture `tex` in `rect`, sampled like its 8-bit image.
    /// Whether it was painted: false without an HDR rendition, on a display with no headroom, and
    /// for software screenshots (they drop paint callbacks). The caller then draws the 8-bit image.
    pub(crate) fn paint_hdr(&self, painter: &egui::Painter, rect: egui::Rect, slot: crate::render::Slot, tex: &crate::render::Tex) -> bool {
        if self.drawing_offscreen {
            return false;
        }
        let (Some(presenter), Some(pixels)) = (self.hdr_presenter.as_ref(), tex.hdr.as_ref()) else { return false };
        if self.renderer.shows_pixel_grid(slot, tex) {
            presenter.paint_pixel_grid(painter, rect, pixels)
        } else {
            presenter.paint(painter, rect, pixels)
        }
    }
}

/// Keep the edited photo's HDR rendition while Original displays its separate SDR texture.
pub(crate) fn loupe_requests_hdr(app: &crate::LightcraftApp, d: &lightcraft_develop::DevelopSettings, overlay: lightcraft_pipeline::Overlay) -> bool {
    app.hdr_active() && lightcraft_engine::media::view_paints_hdr(d, overlay, app.ui.soft_proof.then_some(app.ui.proof))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_pipeline::{DeepImage, DeepSamples, OutputSpace};

    #[test]
    fn only_consistent_float_renders_become_hdr_pixels() {
        let deep = |w, h, n| DeepImage { width: w, height: h, space: OutputSpace::Srgb, samples: DeepSamples::F32(vec![2.0; n]) };
        let p = HdrPixels::of(7, deep(2, 2, 12)).unwrap();
        assert_eq!((p.key, p.width, p.height, p.bytes()), (7, 2, 2, 32));
        assert!(HdrPixels::of(7, deep(2, 2, 5)).is_none(), "short buffers");
        assert!(HdrPixels::of(7, deep(0, 2, 0)).is_none(), "empty");
        assert!(HdrPixels::of(7, deep(usize::MAX, 3, 12)).is_none(), "overflowing sizes");
        let u16s = DeepImage { width: 1, height: 1, space: OutputSpace::Srgb, samples: DeepSamples::U16(vec![0; 3]) };
        assert!(HdrPixels::of(7, u16s).is_none(), "16-bit renders are not HDR");
    }
    #[test]
    fn half_floats_round_trip_and_saturate() {
        let back = |h: u16| {
            let e = i32::from((h >> 10) & 0x1f);
            let m = f32::from(h & 0x3ff);
            if e == 0 { m * 2f32.powi(-24) } else { (1.0 + m / 1024.0) * 2f32.powi(e - 15) }
        };
        assert_eq!(f16_bits(1.0), 0x3c00);
        assert_eq!(f16_bits(16.0), 0x4c00);
        assert_eq!(f16_bits(0.5), 0x3800);
        for v in [1e-6f32, 0.001, 0.18, 0.7, 1.0, 2.5, 15.9, 1000.0] {
            // (half subnormals, below 6.1e-5, have a fixed step of 2^-24)
            let tol = (v * 1e-3).max(2f32.powi(-25));
            assert!((back(f16_bits(v)) - v).abs() <= tol, "{v} -> {}", back(f16_bits(v)));
        }
        assert_eq!(f16_bits(f32::NAN), 0);
        assert_eq!(f16_bits(-3.0), 0);
        assert_eq!(f16_bits(1e9), 0x7bff);
        assert_eq!(f16_bits(f32::INFINITY), 0x7bff);
        assert_eq!(f16_bits(1e-12), 0);
        // Check both tie directions and the adjacent f32 values.
        for (midpoint, expected) in [(0x3300_0000, [0, 0, 1]), (0x33c0_0000, [1, 2, 2])] {
            let samples = [midpoint - 1, midpoint, midpoint + 1];
            assert_eq!(samples.map(|bits| f16_bits(f32::from_bits(bits))), expected);
        }
    }

    #[test]
    fn pixels_become_rgba_half_floats() {
        let deep = DeepImage { width: 2, height: 1, space: OutputSpace::Srgb, samples: DeepSamples::F32(vec![1.0, 2.0, 0.5, 16.0, 0.0, 1.0]) };
        let px = HdrPixels::of(1, deep).unwrap();
        let b = px.rgba_f16();
        assert_eq!(b.len(), 2 * 8);
        let h = |i: usize| u16::from_le_bytes([b[i * 2], b[i * 2 + 1]]);
        assert_eq!([h(0), h(1), h(2), h(3)], [0x3c00, 0x4000, 0x3800, 0x3c00]);
        assert_eq!([h(4), h(7)], [0x4c00, 0x3c00]);
    }
}
