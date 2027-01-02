//! The crop model.
//!
//! The image (w × h pixels after orientation) is rotated by `angle` about its centre. The crop is an
//! axis-aligned rectangle in that rotated frame, stored *normalized* to the image size
//! (`x / w`, `y / h`), so it is independent of preview resolution. The crop must stay inside the
//! rotated image (Lightroom's "Constrain to image").

use serde::{Deserialize, Serialize};

use crate::{Affine, MIN_CROP_FRACTION, Point, Rect, Vec2};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CropGeometry {
    /// Normalized crop rectangle in the rotated frame (0..1 when angle = 0).
    pub rect: Rect,
    /// Straighten angle in degrees, clockwise positive, −45..45.
    pub angle: f64,
}

impl Default for CropGeometry {
    fn default() -> Self {
        Self { rect: Rect::UNIT, angle: 0.0 }
    }
}

/// The shape a crop takes when [`CropGeometry::refit`] moves it to an image of another shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefitShape {
    /// No aspect lock: the uncropped image (straightened or not) becomes the whole new image; any
    /// other crop keeps its pixel aspect ratio.
    Free,
    /// An aspect ratio lock: the crop keeps its pixel aspect ratio, also when it is the whole image.
    Locked,
    /// Locked to the image's own shape ("Original"): the crop takes the new image's aspect ratio.
    Photo,
    /// "Original" with the axes swapped: turn the new image's aspect ratio too.
    TurnedPhoto,
}

impl CropGeometry {
    pub fn is_identity(&self) -> bool {
        self.angle == 0.0 && self.rect == Rect::UNIT
    }

    /// Crop rectangle in pixels of the rotated frame for an image of `w × h`.
    pub fn rect_px(&self, w: f64, h: f64) -> Rect {
        self.rect.scale(w, h)
    }

    /// Transform from *output* (cropped) pixel coordinates to *source* (oriented image) pixel
    /// coordinates, for an output of `out_w × out_h` pixels rendered from a `w × h` source.
    pub fn output_to_source(&self, w: f64, h: f64, out_w: f64, out_h: f64) -> Affine {
        let r = self.rect_px(w, h);
        // output -> crop rect in rotated frame
        let to_rot = Affine::translate(Vec2::new(r.x0, r.y0)) * Affine::scale(r.width() / out_w, r.height() / out_h);
        // rotated frame -> source: inverse rotation about the image centre
        let c = Point::new(w / 2.0, h / 2.0);
        Affine::rotate_about(-self.angle.to_radians(), c) * to_rot
    }

    /// This crop with values no crop tool can produce taken out, for settings read from a file or an
    /// agent (issue #2555): the angle within ±45° (not finite: 0), and the rect clipped to the
    /// bounding box of the image turned by that angle, which holds every crop that stays on the
    /// photo, so a real crop is unchanged while one reaching far past the photo can no longer make
    /// a full-size output of billions of pixels. A rect with nothing left (reversed, or not finite)
    /// is the whole frame.
    pub fn bounded(&self, w: f64, h: f64) -> CropGeometry {
        let angle = if self.angle.is_finite() { self.angle.clamp(-45.0, 45.0) } else { 0.0 };
        let (sin, cos) = angle.to_radians().sin_cos();
        let (bw, bh) = (w * cos.abs() + h * sin.abs(), w * sin.abs() + h * cos.abs());
        let bbox = Rect::from_center(Point::new(w / 2.0, h / 2.0), bw, bh);
        let r = self.rect_px(w, h);
        let finite = [r.x0, r.y0, r.x1, r.y1].iter().all(|v| v.is_finite());
        let inside = r.x0 >= bbox.x0 && r.y0 >= bbox.y0 && r.x1 <= bbox.x1 && r.y1 <= bbox.y1;
        // a reversed rect (right edge left of its left edge, or bottom above top) has a negative size
        let ordered = r.x0 <= r.x1 && r.y0 <= r.y1;
        if finite && inside && ordered {
            // left exactly as stored: a round trip through pixels would change its last bits
            return CropGeometry { rect: self.rect, angle };
        }
        let rect = if finite { r.intersect(&bbox) } else { Rect::new(0.0, 0.0, 0.0, 0.0) };
        let rect = if rect.is_empty() || w <= 0.0 || h <= 0.0 { Rect::UNIT } else { rect.scale(1.0 / w, 1.0 / h) };
        CropGeometry { rect, angle }
    }

    /// Whether every crop corner lies within the rotated image.
    pub fn is_within_image(&self, w: f64, h: f64) -> bool {
        let r = self.rect_px(w, h);
        let back = Affine::rotate_about(-self.angle.to_radians(), Point::new(w / 2.0, h / 2.0));
        r.corners().iter().all(|p| {
            let q = back.apply(*p);
            q.x >= -1e-6 * w && q.y >= -1e-6 * h && q.x <= w * (1.0 + 1e-6) && q.y <= h * (1.0 + 1e-6)
        })
    }

    /// Shrink the crop (about its centre, keeping aspect) and then shift it until it fits inside the
    /// rotated image.
    pub fn constrained(&self, w: f64, h: f64) -> CropGeometry {
        if self.is_within_image(w, h) {
            return *self;
        }
        let r = self.rect_px(w, h);
        // Try moving towards the image centre first.
        let c = Point::new(w / 2.0, h / 2.0);
        let mut best = *self;
        for i in 1..=32 {
            let t = i as f64 / 32.0;
            let nc = r.center().lerp(c, t);
            let cand = CropGeometry { rect: normalized(Rect::from_center(nc, r.width(), r.height()), w, h), angle: self.angle };
            if cand.is_within_image(w, h) {
                return cand;
            }
            best = cand;
        }
        // Then shrink around the centre.
        let s = max_inscribed_scale(w, h, self.angle, r.width(), r.height());
        let nr = Rect::from_center(c, r.width() * s, r.height() * s);
        let _ = best;
        let out = CropGeometry { rect: normalized(nr, w, h), angle: self.angle };
        if [out.rect.x0, out.rect.y0, out.rect.x1, out.rect.y1].iter().all(|v| v.is_finite()) {
            return out;
        }
        // A rect too large for pixel maths (`inf * 0` above): the largest crop of its aspect that
        // fits, else of the image's own.
        let aspect = Some(self.rect.width() / self.rect.height() * (w / h)).filter(|a| a.is_finite() && *a > 0.0);
        crop_fit_angle(w, h, self.angle, aspect)
    }

    /// This crop turned to `angle_deg` on a `w × h` image: kept as it is when it still fits inside
    /// the rotated image, else shrunk about its own centre, keeping its aspect, until it fits
    /// (Lightroom's "Constrain to image"). The generic paths go through here (`develop.set` on
    /// `crop.angle`, `crop.straighten` without `from`, `crop.set {angle}`), so they all give the
    /// same crop (issue #742). The rotate handle, the Straighten slider and the Angle field send
    /// `from` and so reach [`with_angle_from`](Self::with_angle_from) directly: after their first
    /// step they measure against the crop the drag began with, not the previous step's. A crop that
    /// is the largest of its aspect at its own angle (the full photo, or one an earlier turn shrank
    /// to fit) stays the largest at the new angle, so it grows back as the angle returns towards 0°
    /// (issue #1388).
    /// Any other crop never grows: a crop dragged in from a corner still touches two edges of the
    /// photo, and turning it used to swap it for the largest crop of its aspect (issue #1794).
    pub fn with_angle(&self, angle_deg: f64, w: f64, h: f64) -> CropGeometry {
        self.with_angle_from(self.rect, self.angle, angle_deg, w, h)
    }

    /// [`with_angle`](Self::with_angle), but measured against `from` rather than the current
    /// rectangle.
    ///
    /// A rotate drag calls this on every pointer move, so by the second step `self.rect` is
    /// already the previous step's crop, which is by definition the largest of its aspect that fits
    /// and so grows back on the next step (issue #1794). Passing the rectangle the drag started
    /// from keeps every step measured against the crop the user drew. A drawn crop that is not the
    /// largest of its aspect is kept when it still fits, else shrunk about its own centre (which
    /// is not in general the largest crop of its aspect that fits); it never grows past what was
    /// drawn. A `from` that was the largest of its aspect is the fitted crop at each step, which
    /// grows past the drawn one as the angle returns towards 0°.
    ///
    /// `from_angle` is the angle `from` was drawn at. Whether `from` was the largest crop of its
    /// aspect is a property of the crop the user drew, not of where the drag has got to, so it is
    /// asked once, at that angle. Asking it at the running `self.angle` re-classified the crop
    /// mid-drag: a drag that began on the largest crop at a turned angle was declared "not the
    /// largest" on its second step and stopped growing back as the angle returned.
    pub fn with_angle_from(&self, from: Rect, from_angle: f64, angle_deg: f64, w: f64, h: f64) -> CropGeometry {
        let r = from.scale(w, h);
        // a degenerate rect has no aspect to keep: fall back to the image's own
        let aspect = Some(r.width() / r.height()).filter(|a| a.is_finite() && *a > 0.0);
        let largest = crop_fit_angle(w, h, from_angle, aspect).rect;
        let is_largest =
            [(from.x0, largest.x0), (from.y0, largest.y0), (from.x1, largest.x1), (from.y1, largest.y1)].iter().all(|(a, b)| (a - b).abs() < 1e-9);
        let cand = CropGeometry { rect: from, angle: angle_deg };
        if !is_largest && cand.is_within_image(w, h) {
            return cand;
        }
        let fitted = crop_fit_angle(w, h, angle_deg, aspect);
        if is_largest || aspect.is_none() {
            return fitted;
        }
        // shrunk in place, as long as that leaves a crop the drag model would allow
        let min_side = MIN_CROP_FRACTION * w.min(h);
        if let Some(s) = cand.fit_scale_about_centre(w, h).filter(|s| r.width().min(r.height()) * s >= min_side) {
            return CropGeometry { rect: Rect::from_center(r.center(), r.width() * s, r.height() * s).scale(1.0 / w, 1.0 / h), angle: angle_deg };
        }
        // its centre is off the turned photo (a sliver in a corner): centred, at its own size at most
        let f = fitted.rect_px(w, h);
        let Some(s) = Some(r.width() / f.width()).filter(|s| s.is_finite() && *s < 1.0) else {
            return fitted;
        };
        CropGeometry { rect: Rect::from_center(f.center(), f.width() * s, f.height() * s).scale(1.0 / w, 1.0 / h), angle: angle_deg }
    }

    /// This crop, made on a `from` (w, h) image, for an image of size `to` (pasting or syncing a crop,
    /// as Lightroom does): the same crop when the two have the same shape. Otherwise the crop keeps
    /// its angle, its size relative to the largest crop of its aspect, and its centre (in normalized
    /// coordinates) as far as the turned image allows (a crop that would stick out is moved in, so a
    /// straightened crop off the centre can move), and takes the shape `shape` gives it: its own pixel
    /// aspect ratio, or the new image's in either orientation. It is no smaller than the
    /// smallest crop allowed there ([`MIN_CROP_FRACTION`]), where a crop of that shape can be. Invalid sizes or a crop of no
    /// size, keep the crop as it is.
    pub fn refit(&self, (fw, fh): (f64, f64), (tw, th): (f64, f64), shape: RefitShape) -> CropGeometry {
        if ![fw, fh, tw, th].iter().all(|v| v.is_finite() && *v > 0.0) || ((fw / fh) - (tw / th)).abs() <= 1e-6 * (tw / th) {
            return *self;
        }
        let own = crop_fit_angle(fw, fh, self.angle, None).rect;
        let same = |a: Rect, b: Rect| [(a.x0, b.x0), (a.y0, b.y0), (a.x1, b.x1), (a.y1, b.y1)].iter().all(|(a, b)| (a - b).abs() < 1e-9);
        if shape == RefitShape::Free && same(self.rect, own) {
            return crop_fit_angle(tw, th, self.angle, None);
        }
        // a degenerate rect has no aspect to keep: left as it is (the render copes with it)
        let Some(aspect) = self.px_aspect(fw, fh) else {
            return *self;
        };
        let new_aspect = match shape {
            RefitShape::Photo => tw / th,
            RefitShape::TurnedPhoto => th / tw,
            RefitShape::Locked | RefitShape::Free => aspect,
        };
        self.refit_with(fw, fh, tw, th, aspect, new_aspect)
    }

    /// This crop, made on a `from` (w, h) image, for an image of size `to` with the pixel aspect
    /// ratio `ratio` (an aspect lock the image keeps of its own): it keeps its angle, its size
    /// relative to the largest crop of its aspect, and its centre as far as the turned image allows,
    /// as [`CropGeometry::refit`] does. The same crop when it has that ratio on an image of the same
    /// shape; invalid sizes or ratio, or a crop of no size, keep the crop as it is.
    pub fn refit_aspect(&self, (fw, fh): (f64, f64), (tw, th): (f64, f64), ratio: f64) -> CropGeometry {
        if ![fw, fh, tw, th, ratio].iter().all(|v| v.is_finite() && *v > 0.0) {
            return *self;
        }
        let Some(aspect) = self.px_aspect(fw, fh) else {
            return *self;
        };
        let close = |a: f64, b: f64| (a - b).abs() <= 1e-6 * b;
        if close(fw / fh, tw / th) && close(aspect, ratio) {
            return *self;
        }
        self.refit_with(fw, fh, tw, th, aspect, ratio)
    }

    /// The crop's pixel aspect ratio on a `w × h` image; `None` for a crop of no size.
    fn px_aspect(&self, w: f64, h: f64) -> Option<f64> {
        let r = self.rect_px(w, h);
        Some(r.width() / r.height()).filter(|a| a.is_finite() && *a > 0.0)
    }

    /// [`CropGeometry::refit`]'s fit: this crop, of pixel aspect `aspect` on the `fw × fh` image,
    /// as a crop of pixel aspect `new_aspect` on the `tw × th` one.
    fn refit_with(&self, fw: f64, fh: f64, tw: f64, th: f64, aspect: f64, new_aspect: f64) -> CropGeometry {
        let r = self.rect_px(fw, fh);
        let largest = crop_fit_angle(fw, fh, self.angle, Some(aspect)).rect_px(fw, fh);
        let k = Some(r.width() / largest.width()).filter(|k| k.is_finite() && *k > 0.0).map_or(1.0, |k| k.min(1.0));
        let t = crop_fit_angle(tw, th, self.angle, Some(new_aspect)).rect_px(tw, th);
        // the same share of another shape's largest crop can be under the smallest crop allowed there
        let least = MIN_CROP_FRACTION * tw.min(th) / t.width().min(t.height());
        let k = k.max(least.min(1.0));
        let c = self.rect.center();
        let rect = Rect::from_center(Point::new(c.x * tw, c.y * th), t.width() * k, t.height() * k);
        CropGeometry { rect: normalized(rect, tw, th), angle: self.angle }.moved_inside(tw, th).constrained(tw, th)
    }

    /// This crop moved the shortest way that puts it inside the rotated image, so only along an image side it sticks
    /// out of. One too large to fit is centred on that axis, and still sticks out.
    fn moved_inside(&self, w: f64, h: f64) -> CropGeometry {
        if self.is_within_image(w, h) {
            return *self;
        }
        let r = self.rect_px(w, h);
        let (mid, turn) = (Point::new(w / 2.0, h / 2.0), self.angle.to_radians());
        let (s, c) = (turn.sin().abs(), turn.cos().abs());
        // half the crop's extent along each image side, which its centre keeps from the edges
        let (hx, hy) = ((r.width() * c + r.height() * s) / 2.0, (r.width() * s + r.height() * c) / 2.0);
        let keep = |v: f64, half: f64, size: f64| v.min(size - half.min(size / 2.0)).max(half.min(size / 2.0));
        let q = Affine::rotate_about(-turn, mid).apply(r.center());
        let q = Affine::rotate_about(turn, mid).apply(Point::new(keep(q.x, hx, w), keep(q.y, hy, h)));
        CropGeometry { rect: normalized(Rect::from_center(q, r.width(), r.height()), w, h), angle: self.angle }
    }

    /// The largest scale, at most 1, at which this crop shrunk about its own centre lies inside the
    /// rotated image; `None` when its centre is outside it.
    fn fit_scale_about_centre(&self, w: f64, h: f64) -> Option<f64> {
        let r = self.rect_px(w, h);
        let back = Affine::rotate_about(-self.angle.to_radians(), Point::new(w / 2.0, h / 2.0));
        let c = back.apply(r.center());
        if !(0.0..=w).contains(&c.x) || !(0.0..=h).contains(&c.y) {
            return None;
        }
        // each corner, in the image frame, is c + s·d: keep both coordinates in 0..w and 0..h
        let mut s: f64 = 1.0;
        for corner in r.corners() {
            let d = back.apply(corner) - c;
            for (q, dq, max) in [(c.x, d.x, w), (c.y, d.y, h)] {
                if dq > 0.0 {
                    s = s.min((max - q) / dq);
                } else if dq < 0.0 {
                    s = s.min(q / -dq);
                }
            }
        }
        Some(s).filter(|s| s.is_finite() && *s > 0.0)
    }
}

/// Largest scale `s` such that a centred `cw·s × ch·s` rectangle fits inside a `w × h` image rotated
/// by `angle_deg` about its centre.
pub fn max_inscribed_scale(w: f64, h: f64, angle_deg: f64, cw: f64, ch: f64) -> f64 {
    let a = angle_deg.to_radians().abs();
    let (s, c) = a.sin_cos();
    // Half extents of the crop must satisfy, in the image frame (rotated back):
    // |x| c + |y| s <= w/2 and |x| s + |y| c <= h/2 for the crop corner (x, y) = (cw/2, ch/2)·scale.
    let (hx, hy) = (cw / 2.0, ch / 2.0);
    let s1 = (w / 2.0) / (hx * c + hy * s);
    let s2 = (h / 2.0) / (hx * s + hy * c);
    s1.min(s2)
}

/// The biggest crop of the image's own aspect (or `aspect` if given) that fits at `angle_deg`. An edge that lies on the
/// photo's own is exactly 0 or 1, so the whole photo is [`Rect::UNIT`] at any size: a last bit less, as 4024 px gave,
/// counts as a crop (issue #7398).
pub fn crop_fit_angle(w: f64, h: f64, angle_deg: f64, aspect: Option<f64>) -> CropGeometry {
    let a = aspect.unwrap_or(w / h);
    let base = Rect::new(0.0, 0.0, w, h).fit_aspect(a);
    let s = max_inscribed_scale(w, h, angle_deg, base.width(), base.height()).min(1.0);
    let r = Rect::from_center(Point::new(w / 2.0, h / 2.0), base.width() * s, base.height() * s);
    CropGeometry { rect: normalized(r, w, h), angle: angle_deg }
}

/// The pixel rect `r` of a `w × h` image in normalized coordinates, an edge a rounding error off the image's own put on
/// it: 4024 × (1 / 4024) is a little under 1, and the whole photo would be a crop. One pixel is a far larger step on any
/// photo.
fn normalized(r: Rect, w: f64, h: f64) -> Rect {
    let on_edge = |v: f64| if (v - v.round()).abs() < 1e-12 { v.round() } else { v };
    let r = r.scale(1.0 / w, 1.0 / h);
    Rect::new(on_edge(r.x0), on_edge(r.y0), on_edge(r.x1), on_edge(r.y1))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue #2555: `bounded` leaves every crop that stays on the photo exactly as it was, and
    /// clips one reaching far past it to the turned photo's bounding box.
    #[test]
    fn bounded_keeps_real_crops_and_clips_the_rest() {
        for (w, h) in [(6000.0, 4000.0), (4000.0, 6000.0), (9000.0, 1000.0)] {
            for angle in [-45.0, -12.5, 0.0, 0.1, 7.0, 45.0] {
                for aspect in [None, Some(1.0), Some(3.0), Some(0.25)] {
                    let real = crop_fit_angle(w, h, angle, aspect);
                    assert_eq!(real.bounded(w, h), real, "{w}x{h} {angle} {aspect:?}");
                }
            }
            assert_eq!(CropGeometry::default().bounded(w, h), CropGeometry::default());
        }
        let (w, h) = (6000.0, 4000.0);
        let wild = CropGeometry { rect: Rect::new(0.0, 0.0, 1000.0, 1000.0), angle: 5.0 };
        let b = wild.bounded(w, h).rect_px(w, h);
        assert!(b.width() <= w * 1.5 && b.height() <= h * 1.5, "{b:?}");
        // angle beyond the tools' range, or not a number; a rect that is not a number
        assert_eq!(CropGeometry { rect: Rect::UNIT, angle: 400.0 }.bounded(w, h).angle, 45.0);
        assert_eq!(CropGeometry { rect: Rect::UNIT, angle: f64::NAN }.bounded(w, h).angle, 0.0);
        let nan = CropGeometry { rect: Rect::new(f64::NAN, 0.0, 1.0, 1.0), angle: 3.0 }.bounded(w, h);
        assert_eq!(nan.rect, Rect::UNIT);
        // a crop entirely off the turned photo has nothing left: the whole frame
        let off = CropGeometry { rect: Rect::new(50.0, 50.0, 60.0, 60.0), angle: 10.0 }.bounded(w, h);
        assert_eq!(off.rect, Rect::UNIT);
        // a reversed rect inside the photo is the whole frame, never a negative size
        let reversed = CropGeometry { rect: Rect::new(0.8, 0.2, 0.2, 0.8), angle: 0.0 }.bounded(w, h);
        assert_eq!(reversed.rect, Rect::UNIT);
        let flipped = CropGeometry { rect: Rect::new(0.2, 0.8, 0.8, 0.2), angle: 3.0 }.bounded(w, h);
        assert_eq!(flipped.rect, Rect::UNIT);
        // a zero-size crop is left as it was
        let line = CropGeometry { rect: Rect::new(0.5, 0.2, 0.5, 0.8), angle: 0.0 };
        assert_eq!(line.bounded(w, h), line);
    }

    /// Issue #7398: the largest crop of a photo's own aspect is the whole photo, whatever its size rounds to.
    #[test]
    fn the_largest_crop_of_the_photos_own_aspect_is_the_whole_photo() {
        for w in (40..12_000).step_by(37) {
            for h in [w * 2 / 3, w * 3 / 4, w / 2 + 1, w] {
                for (w, h) in [(f64::from(w), f64::from(h)), (f64::from(h), f64::from(w))] {
                    assert_eq!(crop_fit_angle(w, h, 0.0, None).rect, Rect::UNIT, "{w}x{h}");
                }
            }
        }
        for (w, h, a) in [(6048.0, 4024.0, 6048.0 / 4024.0), (4024.0, 6048.0, 4024.0 / 6048.0), (7728.0, 5152.0, 3.0 / 2.0)] {
            assert_eq!(crop_fit_angle(w, h, 0.0, Some(a)).rect, Rect::UNIT, "{w}x{h} at {a}");
        }
    }

    #[test]
    fn identity_maps_pixels() {
        let c = CropGeometry::default();
        let t = c.output_to_source(400.0, 300.0, 400.0, 300.0);
        let p = t.apply(Point::new(10.0, 20.0));
        assert!((p.x - 10.0).abs() < 1e-9 && (p.y - 20.0).abs() < 1e-9);
    }

    #[test]
    fn rotated_fit_is_inside() {
        for ang in [-45.0, -10.0, 0.0, 3.5, 30.0, 45.0] {
            let c = crop_fit_angle(600.0, 400.0, ang, None);
            assert!(c.is_within_image(600.0, 400.0), "{ang}");
            // and maximal: 1% bigger does not fit (except angle 0 where it equals the image)
            let big = CropGeometry { rect: Rect::from_center(c.rect.center(), c.rect.width() * 1.01, c.rect.height() * 1.01), angle: ang };
            assert!(!big.is_within_image(600.0, 400.0), "{ang}");
        }
    }

    #[test]
    fn constrain_pulls_crop_inside() {
        let c = CropGeometry { rect: Rect::new(0.5, 0.5, 1.4, 1.2), angle: 12.0 };
        let k = c.constrained(300.0, 200.0);
        assert!(k.is_within_image(300.0, 200.0));
    }

    #[test]
    fn with_angle_keeps_a_crop_that_still_fits() {
        // a small centred crop fits at a few degrees: the angle changes, the rect does not
        let c = CropGeometry { rect: Rect::new(0.3, 0.3, 0.7, 0.7), angle: 0.0 };
        for ang in [-3.0, 0.5, 2.0, 5.0] {
            let t = c.with_angle(ang, 600.0, 400.0);
            assert_eq!(t.rect, c.rect, "{ang}°");
            assert_eq!(t.angle, ang);
        }
    }

    #[test]
    fn with_angle_shrinks_a_crop_that_no_longer_fits_keeping_its_aspect() {
        for (rect, ang) in [(Rect::UNIT, 15.0), (Rect::new(0.0, 0.1, 0.8, 0.9), -20.0), (Rect::new(0.2, 0.0, 0.8, 1.0), 45.0)] {
            let c = CropGeometry { rect, angle: 0.0 };
            let t = c.with_angle(ang, 600.0, 400.0);
            assert!(t.is_within_image(600.0, 400.0), "{rect:?} at {ang}°");
            let (a, b) = (c.rect_px(600.0, 400.0), t.rect_px(600.0, 400.0));
            assert!((a.aspect() - b.aspect()).abs() < 1e-9, "aspect kept: {} vs {}", a.aspect(), b.aspect());
            assert_eq!(t.angle, ang);
        }
    }

    #[test]
    fn with_angle_grows_a_fitted_crop_back_as_the_angle_returns() {
        // issue #1388: the crop a turn shrank to fit is the largest of its aspect; turning back
        // gives the largest at the new angle, not the shrunk one again
        for aspect in [None, Some(1.0), Some(16.0 / 9.0)] {
            let mut c = crop_fit_angle(600.0, 400.0, 0.0, aspect);
            for ang in [10.0, 25.0, -25.0, 7.0, 0.0] {
                c = c.with_angle(ang, 600.0, 400.0);
                let want = crop_fit_angle(600.0, 400.0, ang, aspect);
                assert!(
                    (c.rect.width() - want.rect.width()).abs() < 1e-9 && (c.rect.height() - want.rect.height()).abs() < 1e-9,
                    "{aspect:?} at {ang}°: {c:?} vs {want:?}"
                );
            }
        }
    }

    #[test]
    fn with_angle_from_keeps_the_drawn_crop_across_a_round_trip() {
        // issue #1794: a rotate drag re-enters with_angle on every pointer move, so each step must
        // be measured against the crop the drag started from. Measuring against the previous step's
        // shrunken crop made it "the largest of its aspect", and the next step grew it back — so a
        // centred 0.1..0.9 crop came home as the whole photo.
        let (w, h) = (1000.0_f64, 667.0_f64);
        let drawn = Rect::new(0.1, 0.1, 0.9, 0.9);
        let width_of = |r: Rect| r.scale(w, h).width();
        let mut c = CropGeometry { rect: drawn, angle: 0.0 };
        for ang in [10.0, 20.0, 25.0, 30.0, 20.0, 10.0, 5.0, 0.0] {
            c = c.with_angle_from(drawn, 0.0, ang, w, h);
            assert!(c.is_within_image(w, h), "{ang}°: {c:?}");
        }
        let end = width_of(c.rect);
        assert!((end - width_of(drawn)).abs() < 1e-6, "the drawn crop must come home whole: {} -> {end}", width_of(drawn));
        // and the path is symmetric: reaching 10° directly or by way of 30° gives the same crop,
        // because every step is measured against the same drawn rect
        let mut direct = CropGeometry { rect: drawn, angle: 0.0 };
        direct = direct.with_angle_from(drawn, 0.0, 10.0, w, h);
        let mut via = CropGeometry { rect: drawn, angle: 0.0 };
        for ang in [30.0, 20.0] {
            via = via.with_angle_from(drawn, 0.0, ang, w, h);
        }
        via = via.with_angle_from(drawn, 0.0, 10.0, w, h);
        assert!((direct.rect.width() - via.rect.width()).abs() < 1e-9, "{direct:?} vs {via:?}");
    }

    #[test]
    fn with_angle_from_still_grows_a_fitted_crop_back() {
        // issue #1388 still holds when the drag passes its starting crop: a crop that was the
        // largest of its aspect when the drag began is still the largest after it
        let (w, h) = (600.0_f64, 400.0_f64);
        for aspect in [None, Some(1.0)] {
            let start = crop_fit_angle(w, h, 0.0, aspect).rect;
            let mut c = CropGeometry { rect: start, angle: 0.0 };
            for ang in [10.0, 25.0, -25.0, 0.0] {
                c = c.with_angle_from(start, 0.0, ang, w, h);
                let want = crop_fit_angle(w, h, ang, aspect).rect;
                assert!((c.rect.width() - want.width()).abs() < 1e-9, "{aspect:?} at {ang}°: {c:?} vs {want:?}");
            }
        }
    }

    #[test]
    fn with_angle_from_grows_a_crop_back_when_the_drag_starts_turned() {
        // the crop the drag began on is the largest of its aspect, but the drag starts at 30°, not
        // at 0°: the classification belongs to the crop the user drew, so it is asked once, at the
        // angle that crop was drawn at. Re-deriving it against the angle each step happens to be at
        // (issue #1388's test above asks at 0°, where the two agree) calls the crop "not the
        // largest" from the second step, and it stays shrunk when the angle comes home
        // (PR #1876 review: 413.017532, 371.281292, 371.281292 where the answer is 413, 481, 600)
        let (w, h) = (600.0_f64, 400.0_f64);
        for aspect in [None, Some(1.0)] {
            let start = crop_fit_angle(w, h, 30.0, aspect).rect;
            let mut c = CropGeometry { rect: start, angle: 30.0 };
            for ang in [20.0, 10.0, 0.0] {
                c = c.with_angle_from(start, 30.0, ang, w, h);
                let want = crop_fit_angle(w, h, ang, aspect).rect;
                // the whole rect, not just its width: a larger crop with a moved centre is not the fit
                let moved =
                    (c.rect.x0 - want.x0).abs().max((c.rect.y0 - want.y0).abs()).max((c.rect.x1 - want.x1).abs()).max((c.rect.y1 - want.y1).abs());
                assert!(moved < 1e-9, "{aspect:?} at {ang}°: {:?} vs {want:?}", c.rect);
                assert!(c.is_within_image(w, h), "{aspect:?} at {ang}°: {c:?}");
            }
        }
    }

    #[test]
    fn with_angle_shrinks_a_crop_against_the_edge_about_its_own_centre() {
        // issue #1794: a crop dragged in from one corner keeps the opposite corner on the photo's,
        // so it stops fitting at the first fraction of a degree; it used to become the largest crop
        // of its aspect, nearly the whole photo
        let (w, h) = (600.0, 400.0);
        let c = CropGeometry { rect: Rect::new(0.0, 0.0, 0.6, 0.6), angle: 0.0 };
        let a = c.rect_px(w, h);
        for ang in [-10.0, -1.0, 0.5, 3.0, 20.0] {
            let t = c.with_angle(ang, w, h);
            let b = t.rect_px(w, h);
            assert!(t.is_within_image(w, h), "{ang}°");
            assert_eq!(t.angle, ang);
            assert!(b.width() <= a.width() + 1e-9, "{ang}°: never larger than the crop made, {} vs {}", b.width(), a.width());
            assert!((a.aspect() - b.aspect()).abs() < 1e-9, "{ang}°: aspect kept");
            assert!(b.center().dist(a.center()) < 1e-9, "{ang}°: shrunk about its own centre");
            // as large as fits there: 1 % bigger about the same centre does not
            let big = CropGeometry { rect: Rect::from_center(t.rect.center(), t.rect.width() * 1.01, t.rect.height() * 1.01), angle: ang };
            assert!(!big.is_within_image(w, h), "{ang}°: the largest about its centre");
        }
        // a small turn is a small change, not a jump
        let t = c.with_angle(0.5, w, h).rect_px(w, h);
        assert!(t.width() > 0.97 * a.width(), "0.5° keeps nearly all of the crop: {} of {}", t.width(), a.width());
    }

    #[test]
    fn with_angle_never_grows_a_crop_whose_centre_leaves_the_photo() {
        // a sliver in the corner: at 45° its centre is outside the turned photo, so it can't shrink
        // in place; it moves to the centre at its own size, not at the largest of its aspect
        let (w, h) = (600.0, 400.0);
        let c = CropGeometry { rect: Rect::new(0.0, 0.0, 0.05, 0.05), angle: 0.0 };
        let a = c.rect_px(w, h);
        let t = c.with_angle(45.0, w, h);
        let b = t.rect_px(w, h);
        assert!(t.is_within_image(w, h));
        assert!(b.width() <= a.width() + 1e-9 && (a.aspect() - b.aspect()).abs() < 1e-9, "{b:?} from {a:?}");
        assert!(b.center().dist(Point::new(w / 2.0, h / 2.0)) < 1e-9, "centred: {b:?}");
    }

    #[test]
    fn with_angle_survives_a_degenerate_crop() {
        // zero height: no aspect to keep (width / height = ∞)
        let c = CropGeometry { rect: Rect::new(0.0, 0.5, 1.0, 0.5), angle: 0.0 };
        let t = c.with_angle(30.0, 600.0, 400.0);
        assert!(t.is_within_image(600.0, 400.0));
        assert!([t.rect.x0, t.rect.y0, t.rect.x1, t.rect.y1].iter().all(|v| v.is_finite()));
    }

    #[test]
    fn half_crop_maps_to_centre_quadrant() {
        let c = CropGeometry { rect: Rect::new(0.25, 0.25, 0.75, 0.75), angle: 0.0 };
        let t = c.output_to_source(100.0, 100.0, 50.0, 50.0);
        let p = t.apply(Point::new(0.0, 0.0));
        assert!((p.x - 25.0).abs() < 1e-9 && (p.y - 25.0).abs() < 1e-9);
    }

    #[test]
    fn constrained_huge_rect_is_finite_and_inside() {
        for rect in [Rect::new(0.0, 0.0, 1e308, 1e308), Rect::new(-1e308, -1e308, 1e308, 1e308), Rect::new(0.0, 0.0, 1e308, 0.5)] {
            for angle in [0.0, 30.0] {
                let c = CropGeometry { rect, angle }.constrained(400.0, 300.0);
                let r = c.rect;
                assert!([r.x0, r.y0, r.x1, r.y1].iter().all(|v| v.is_finite()), "{rect:?} {angle}: {r:?}");
                assert!(c.is_within_image(400.0, 300.0), "{rect:?} {angle}: {r:?}");
            }
        }
    }

    #[test]
    fn refit_keeps_the_same_crop_on_a_photo_of_the_same_shape() {
        let c = CropGeometry { rect: Rect::new(0.1, 0.2, 0.6, 0.9), angle: 4.0 };
        assert_eq!(c.refit((600.0, 400.0), (3000.0, 2000.0), RefitShape::Free), c);
    }

    #[test]
    fn refit_keeps_the_crop_aspect_on_a_photo_of_another_shape() {
        let px = |c: CropGeometry, w: f64, h: f64| c.rect_px(w, h);
        // a square crop left of centre in a 3:2 landscape, pasted onto a 2:3 portrait
        let sq = CropGeometry { rect: Rect::new(0.3 - 100.0 / 600.0, 0.1, 0.3 + 100.0 / 600.0, 0.6), angle: 0.0 };
        assert!((px(sq, 600.0, 400.0).aspect() - 1.0).abs() < 1e-9);
        let t = sq.refit((600.0, 400.0), (400.0, 600.0), RefitShape::Free);
        let r = px(t, 400.0, 600.0);
        assert!((r.aspect() - 1.0).abs() < 1e-9, "{r:?}");
        // half the largest square on either photo (400 px tall there, 400 px wide here)
        assert!((r.width() - 200.0).abs() < 1e-6, "{r:?}");
        let (c0, c1) = (sq.rect.center(), t.rect.center());
        assert!((c0.x - c1.x).abs() < 1e-9 && (c0.y - c1.y).abs() < 1e-9, "centred where it was: {:?}", t.rect);
        assert!(t.is_within_image(400.0, 600.0));
        // a 16:9 crop straightened by 8° onto a square photo stays 16:9 and inside the turned photo
        let wide = crop_fit_angle(600.0, 400.0, 8.0, Some(16.0 / 9.0));
        let t = wide.refit((600.0, 400.0), (500.0, 500.0), RefitShape::Free);
        assert!((px(t, 500.0, 500.0).aspect() - 16.0 / 9.0).abs() < 1e-9);
        assert_eq!(t.angle, 8.0);
        assert!(t.is_within_image(500.0, 500.0));
    }

    #[test]
    fn refit_aspect_gives_the_crop_the_ratio_where_it_was() {
        // a square, half the largest one, high on a portrait, onto a landscape locked to 3:1: 3:1 at
        // half the largest 3:1, where it was (it fits there, so it isn't moved in)
        let sq = CropGeometry { rect: Rect::new(0.25, 0.2 - 1.0 / 6.0, 0.75, 0.2 + 1.0 / 6.0), angle: 0.0 };
        let t = sq.refit_aspect((4000.0, 6000.0), (6000.0, 4000.0), 3.0);
        let r = t.rect_px(6000.0, 4000.0);
        let largest = crop_fit_angle(6000.0, 4000.0, 0.0, Some(3.0)).rect_px(6000.0, 4000.0);
        assert!((r.aspect() - 3.0).abs() < 1e-9 && (r.width() - largest.width() / 2.0).abs() < 1e-6, "{r:?}");
        let (c0, c1) = (sq.rect.center(), t.rect.center());
        assert!((c0.x - c1.x).abs() < 1e-9 && (c0.y - c1.y).abs() < 1e-9, "centred where it was: {:?}", t.rect);
        // on a photo of the same shape it takes the ratio too, inside the turned photo
        let tilted = CropGeometry { angle: 4.0, ..sq };
        let t = tilted.refit_aspect((4000.0, 6000.0), (2000.0, 3000.0), 0.8);
        assert!((t.rect_px(2000.0, 3000.0).aspect() - 0.8).abs() < 1e-9 && t.is_within_image(2000.0, 3000.0), "{:?}", t.rect);
        assert_eq!(sq.refit_aspect((4000.0, 6000.0), (2000.0, 3000.0), 1.0), sq, "it has the ratio already");
        assert_eq!(sq.refit_aspect((4000.0, 6000.0), (6000.0, 4000.0), f64::NAN), sq);
    }

    /// Pasting the smallest crop onto a photo of another shape used to give one under the minimum there.
    #[test]
    fn refit_keeps_a_small_crop_at_or_over_the_smallest_allowed() {
        let min = MIN_CROP_FRACTION * 4000.0 * (1.0 - 1e-9);
        for angle in [0.0, 7.0] {
            let small = CropGeometry { rect: Rect::new(0.49, 0.49, 0.51, 0.51), angle };
            let r = small.rect_px(6000.0, 4000.0);
            assert!(r.width().min(r.height()) >= min, "allowed on the photo it was drawn on: {r:?}");
            let refitted = |t: CropGeometry, aspect: f64| {
                let r = t.rect_px(4000.0, 6000.0);
                assert!(r.width().min(r.height()) >= min && (r.aspect() - aspect).abs() < 1e-9, "{angle}°, {aspect}: {r:?}");
                assert!(t.is_within_image(4000.0, 6000.0));
            };
            refitted(small.refit((6000.0, 4000.0), (4000.0, 6000.0), RefitShape::Free), 1.5);
            refitted(small.refit((6000.0, 4000.0), (4000.0, 6000.0), RefitShape::Photo), 2.0 / 3.0);
            refitted(small.refit_aspect((6000.0, 4000.0), (4000.0, 6000.0), 3.0), 3.0);
        }
        // a ratio so wide that its largest crop is under the minimum takes that largest one
        let sliver = CropGeometry { rect: Rect::new(0.25, 0.5, 0.75, 0.505), angle: 0.0 };
        let t = sliver.refit((6000.0, 4000.0), (4000.0, 6000.0), RefitShape::Free);
        assert!((t.rect.width() - 1.0).abs() < 1e-9 && t.is_within_image(4000.0, 6000.0), "{:?}", t.rect);
    }

    #[test]
    fn refit_of_an_uncropped_photo_is_the_whole_new_photo() {
        assert_eq!(CropGeometry::default().refit((600.0, 400.0), (400.0, 600.0), RefitShape::Free), CropGeometry::default());
        let straight = crop_fit_angle(600.0, 400.0, 5.0, None);
        assert_eq!(straight.refit((600.0, 400.0), (400.0, 600.0), RefitShape::Free), crop_fit_angle(400.0, 600.0, 5.0, None));
    }

    fn near(a: Rect, b: [f64; 4]) -> bool {
        [a.x0, a.y0, a.x1, a.y1].iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-6)
    }

    #[test]
    fn refit_keeps_a_locked_aspect_also_on_the_whole_photo() {
        // 3:2 chosen on a 3:2 photo is the whole photo; on a 2:3 one it is a centred 3:2 band
        let t = CropGeometry::default().refit((6000.0, 4000.0), (4000.0, 6000.0), RefitShape::Locked);
        assert!(near(t.rect, [0.0, 1.0 / 3.6, 1.0, 1.0 - 1.0 / 3.6]), "{:?}", t.rect);
        assert!((t.rect_px(4000.0, 6000.0).aspect() - 1.5).abs() < 1e-9);
        // straightened as well: the largest 3:2 crop at that angle
        let straight = crop_fit_angle(600.0, 400.0, 5.0, None);
        let t = straight.refit((600.0, 400.0), (400.0, 600.0), RefitShape::Locked);
        let want = crop_fit_angle(400.0, 600.0, 5.0, Some(1.5));
        assert!(t.angle == 5.0 && near(t.rect, [want.rect.x0, want.rect.y0, want.rect.x1, want.rect.y1]), "{t:?} vs {want:?}");
    }

    #[test]
    fn refit_of_an_original_lock_takes_the_new_photos_shape() {
        assert_eq!(CropGeometry::default().refit((600.0, 400.0), (400.0, 600.0), RefitShape::Photo), CropGeometry::default());
        // half the photo, 3:2, centred left of the middle: half the portrait, 2:3, centred there too
        let c = CropGeometry { rect: Rect::from_center(Point::new(0.4, 0.5), 0.5, 0.5), angle: 0.0 };
        let t = c.refit((600.0, 400.0), (400.0, 600.0), RefitShape::Photo);
        assert!(near(t.rect, [0.15, 0.25, 0.65, 0.75]), "{:?}", t.rect);
    }

    /// An edge carried onto the new photo's own edge is exactly on it, whatever the size rounds to: a last bit less
    /// counts as a crop. One pixel short of the edge is a real crop, also on a very large photo.
    #[test]
    fn refit_puts_an_edge_on_the_new_photos_edge_and_keeps_one_a_pixel_short() {
        let from = (6000.0, 4000.0);
        // the left half, full height: a narrower photo gets its full width, moved in from the left
        let left = CropGeometry { rect: Rect::new(0.0, 0.0, 0.5, 1.0), angle: 0.0 };
        for w in (40..12_000).step_by(37).map(f64::from).chain([4024.0, 6048.0]) {
            for h in [(w * 0.7).round(), (w * 1.6).round(), 4024.0, 6048.0] {
                assert_eq!(CropGeometry::default().refit(from, (w, h), RefitShape::Photo), CropGeometry::default(), "{w}x{h}");
                assert_eq!(CropGeometry::default().refit_aspect(from, (w, h), w / h), CropGeometry::default(), "{w}x{h}");
                let over = CropGeometry { rect: Rect::new(-0.1, -0.1, 1.1, 1.1), angle: 0.0 };
                assert_eq!(over.constrained(w, h), CropGeometry::default(), "{w}x{h}");
                let r = left.refit(from, (w, h), RefitShape::Locked).rect;
                let (full_width, full_height) = (w / h <= 0.75, w / h >= 0.75);
                assert!(!full_width || (r.x0, r.x1) == (0.0, 1.0), "{w}x{h}: {r:?}");
                assert!(!full_height || (r.y0, r.y1) == (0.0, 1.0), "{w}x{h}: {r:?}");
            }
        }
        let (w, h) = (65_000.0, 43_000.0);
        let short = CropGeometry { rect: Rect::new(0.0, 0.0, 1.0 - 1.0 / w, 1.0 - 1.0 / h), angle: 0.0 };
        let r = short.refit((w, h), (h, w), RefitShape::Photo).rect_px(h, w);
        assert!(r.x1 < h - 0.5 && r.y1 < w - 0.5, "{r:?}");
    }

    #[test]
    fn refit_moves_a_turned_crop_off_the_centre_inside_the_new_photo() {
        // a square turned 20° left of centre: kept square and turned, but moved in to fit
        let c = CropGeometry { rect: Rect::new(0.1, 0.2, 0.5, 0.8), angle: 20.0 };
        assert!((c.rect_px(600.0, 400.0).aspect() - 1.0).abs() < 1e-9);
        let t = c.refit((600.0, 400.0), (400.0, 600.0), RefitShape::Free);
        assert_eq!(t.angle, 20.0);
        assert!((t.rect_px(400.0, 600.0).aspect() - 1.0).abs() < 1e-9, "{:?}", t.rect);
        assert!(t.is_within_image(400.0, 600.0), "{:?}", t.rect);
        let x = t.rect.center().x;
        assert!(x > c.rect.center().x && x < 0.5, "moved in, not to the middle: {:?}", t.rect);
    }

    /// A crop that sticks out on one side moves only there, and only up to the edge.
    #[test]
    fn refit_moves_a_crop_only_on_the_side_it_sticks_out_of() {
        let (from, to) = ((600.0, 400.0), (400.0, 600.0));
        let center = |c: CropGeometry, (w, h): (f64, f64)| {
            let back = Affine::rotate_about(-c.angle.to_radians(), Point::new(w / 2.0, h / 2.0));
            back.apply(c.rect_px(w, h).center())
        };
        // a square against the top left corner
        let c = CropGeometry { rect: Rect::new(0.0, 0.0, 0.5, 0.75), angle: 0.0 };
        let t = c.refit(from, to, RefitShape::Free);
        assert_eq!(t.rect.x0, 0.0);
        assert!((t.rect.center().y - c.rect.center().y).abs() < 1e-9, "{t:?}");
        // the same on a turned photo, along its own sides
        let c = CropGeometry { rect: Rect::new(0.1, 0.2, 0.5, 0.8), angle: 8.0 };
        let t = c.refit(from, to, RefitShape::Free);
        let wanted = CropGeometry { rect: Rect::from_center(c.rect.center(), t.rect.width(), t.rect.height()), angle: 8.0 };
        assert!(!wanted.is_within_image(to.0, to.1) && t.is_within_image(to.0, to.1), "{t:?}");
        let (was, now) = (center(wanted, to), center(t, to));
        assert!(now.x > was.x && (now.y - was.y).abs() < 1e-6, "{was:?} {now:?}");
        let nearer = CropGeometry { rect: t.rect.translate(Vec2::new(-0.5 / to.0, 0.0)), angle: 8.0 };
        assert!(!nearer.is_within_image(to.0, to.1), "it stops at the edge: {t:?}");
    }

    #[test]
    fn refit_survives_degenerate_crops_and_sizes() {
        let flat = CropGeometry { rect: Rect::new(0.0, 0.5, 1.0, 0.5), angle: 0.0 };
        assert_eq!(flat.refit((600.0, 400.0), (400.0, 600.0), RefitShape::Free), flat);
        let c = CropGeometry { rect: Rect::new(0.1, 0.1, 0.5, 0.5), angle: 0.0 };
        for (from, to) in [((0.0, 400.0), (400.0, 600.0)), ((600.0, 400.0), (f64::NAN, 600.0)), ((600.0, 400.0), (400.0, f64::INFINITY))] {
            assert_eq!(c.refit(from, to, RefitShape::Free), c);
        }
    }
}
