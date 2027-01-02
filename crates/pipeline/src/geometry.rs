//! Output framing: user orientation, lens corrections and perspective ([`Warp`]), crop + straighten,
//! flips — and the mapping between output pixels and normalized coordinates (used by masks, spots and
//! on-canvas tools).
//!
//! Normalized coordinates (masks, spots, crop) refer to the *transformed* image: the oriented source after
//! lens correction and perspective, at the source's size. Everything is sampled in one resample.

use lightcraft_develop::{DevelopSettings, EmbeddedLens};
use lightcraft_geom::{Affine, CropGeometry, Homography, Orientation, Point, Rect, Vec2};
use lightcraft_raster::resample::{Filter, resize};
use lightcraft_raster::{Plane, Rgb32f, par_rows};

use crate::optics::{Warp, reorient_lens};

/// Linear value of areas outside the source after a warp (a light neutral, like an empty canvas).
pub const BLANK: [f32; 3] = [0.55, 0.55, 0.55];

/// The smallest share of its size a render shrinks a crop to: a crop that shows only the photo at no size this large
/// about its centre is drawn at this size all the same.
const MIN_FIT: f64 = 0.02;

/// The part of `warp` a crop must stay inside: the lens corrections, and the perspective too `with_persp`. `None` when
/// that moves no pixels.
fn limiting_warp(warp: Option<&Warp>, with_persp: bool) -> Option<std::borrow::Cow<'_, Warp>> {
    let full = warp.filter(|w| w.moves_pixels())?;
    if with_persp || full.persp == Homography::IDENTITY {
        return Some(std::borrow::Cow::Borrowed(full));
    }
    let mut o = full.clone();
    o.persp = Homography::IDENTITY;
    o.persp_inv = Homography::IDENTITY;
    o.moves_pixels().then_some(std::borrow::Cow::Owned(o))
}

/// How far inside each edge of an `ow × oh` photo the point `p` of a crop (its own 0..1 coordinates, `a` maps them to
/// transformed pixels) is read from on plane `ch`, as shares of the photo's size; negative past the edge.
fn edge_margins(wp: &Warp, a: &Affine, ow: f64, oh: f64, p: Point, ch: usize) -> [f64; 4] {
    let s = wp.to_source(a.apply(p), ch);
    let (x, y) = (s.x / ow, s.y / oh);
    [x + 1e-6, 1.0 + 1e-6 - x, y + 1e-6, 1.0 + 1e-6 - y]
}

/// The points a part of a crop is tested at: its boundary, as offsets from its centre for a part of size 1.
fn outline() -> impl Iterator<Item = Vec2> {
    (0..=48).flat_map(|i| {
        let u = i as f64 / 48.0 - 0.5;
        [(u, -0.5), (u, 0.5), (-0.5, u), (0.5, u)].map(|(x, y)| Vec2::new(x, y))
    })
}

/// The colour planes to test.
fn planes(wp: &Warp) -> &'static [usize] {
    if wp.per_channel() { &[0, 1, 2] } else { &[1] }
}

/// Whether a part of `crop` on an `ow × oh` photo shows only the photo through `wp`: the part `t` times the crop's size
/// about `c`, in the crop's own 0..1 coordinates.
fn crop_fits<'a>(wp: &'a Warp, crop: &CropGeometry, ow: f64, oh: f64) -> impl Fn(Point, f64) -> bool + 'a {
    let planes = planes(wp);
    let a = crop.output_to_source(ow, oh, 1.0, 1.0);
    move |c: Point, t: f64| {
        outline().all(|d| {
            let p = Point::new(c.x + t * d.x, c.y + t * d.y);
            planes.iter().all(|&ch| edge_margins(wp, &a, ow, oh, p, ch).iter().all(|m| *m >= 0.0))
        })
    }
}

/// The largest scale in `lo..hi` at which `fits` holds, by bisection; `lo` is one that does, or 0.
fn largest_fit(fits: impl Fn(f64) -> bool, mut lo: f64, mut hi: f64, steps: u32) -> f64 {
    for _ in 0..steps {
        let m = (lo + hi) / 2.0;
        if fits(m) { lo = m } else { hi = m }
    }
    lo
}

/// The largest part of at least [`MIN_FIT`] that `fits` ([`crop_fits`]) about the centres of a grid over the crop.
fn largest_on_grid(fits: impl Fn(Point, f64) -> bool) -> Option<(Point, f64)> {
    const N: u32 = 32;
    let at = |i: u32| f64::from(i) / f64::from(N);
    let mut centres: Vec<Point> = (1..N).flat_map(|i| (1..N).map(move |j| Point::new(at(i), at(j)))).collect();
    // nearest the crop's centre first, so that of parts alike in size the nearest is kept
    centres.sort_by(|a, b| a.dist(Point::new(0.5, 0.5)).total_cmp(&b.dist(Point::new(0.5, 0.5))));
    let mut best: Option<(Point, f64)> = None;
    for c in centres {
        // the largest part about `c` that stays within the crop, and the size it must reach to be kept
        let room = 2.0 * c.x.min(1.0 - c.x).min(c.y).min(1.0 - c.y);
        let need = best.map_or(MIN_FIT, |(_, t)| t + 1e-3);
        if need <= room && fits(c, need) {
            let t = if fits(c, room) { room } else { largest_fit(|t| fits(c, t), need, room, 12) };
            best = Some((c, t));
        }
    }
    best
}

/// The largest part of `crop` of at least [`MIN_FIT`] that shows only the photo, wherever in the crop it is, as its
/// centre and scale ([`crop_fits`]). `None` when none is found.
///
/// A grid of centres, then an ellipsoid search over centre and scale for a larger part. Through a perspective warp the
/// parts that fit are a convex set, so the search finds the largest however thin the strip of photo left in the crop
/// is, which the grid can step over. A lens warp bends the edges and can make the set non-convex, which the grid is
/// for: a part returned still fits, but a larger one, or a very thin one, may be missed.
fn largest_part(wp: &Warp, crop: &CropGeometry, ow: f64, oh: f64) -> Option<(Point, f64)> {
    let planes = planes(wp);
    let a = crop.output_to_source(ow, oh, 1.0, 1.0);
    let dot = |u: [f64; 3], v: [f64; 3]| u[0] * v[0] + u[1] * v[1] + u[2] * v[2];
    // centre x, centre y, scale; the ellipsoid `q` about `x` starts around all of 0..1 of each
    let mut x = [0.5; 3];
    let mut q = [[0.75, 0.0, 0.0], [0.0, 0.75, 0.0], [0.0, 0.0, 0.75]];
    let mut best = largest_on_grid(crop_fits(wp, crop, ow, oh));
    for _ in 0..600 {
        let [cx, cy, t] = x;
        // `cut` points into the half of the ellipsoid to drop
        let cut = if t < best.map_or(MIN_FIT, |(_, t)| t) {
            [0.0, 0.0, -1.0]
        } else if cx - t / 2.0 < 0.0 {
            [-1.0, 0.0, 0.5]
        } else if cx + t / 2.0 > 1.0 {
            [1.0, 0.0, 0.5]
        } else if cy - t / 2.0 < 0.0 {
            [0.0, -1.0, 0.5]
        } else if cy + t / 2.0 > 1.0 {
            [0.0, 1.0, 0.5]
        } else {
            // the point of the part that reaches furthest past the photo
            let mut worst: Option<(f64, Vec2, usize, usize)> = None;
            for d in outline() {
                let p = Point::new(cx + t * d.x, cy + t * d.y);
                for &ch in planes {
                    for (edge, m) in edge_margins(wp, &a, ow, oh, p, ch).into_iter().enumerate() {
                        if (m < 0.0 || m.is_nan()) && worst.is_none_or(|w| m < w.0) {
                            worst = Some((m, d, ch, edge));
                        }
                    }
                }
            }
            match worst {
                // towards the photo: up the margin's slope
                Some((_, d, ch, edge)) => {
                    let margin = |dx: f64, dy: f64| edge_margins(wp, &a, ow, oh, Point::new(cx + t * d.x + dx, cy + t * d.y + dy), ch)[edge];
                    let h = 1e-6;
                    let (gx, gy) = (margin(h, 0.0) - margin(-h, 0.0), margin(0.0, h) - margin(0.0, -h));
                    [-gx, -gy, -(gx * d.x + gy * d.y)]
                }
                // it fits, and is the largest yet: only larger ones are of interest now
                None => {
                    best = Some((Point::new(cx, cy), t));
                    [0.0, 0.0, -1.0]
                }
            }
        };
        let length = dot(cut, cut).sqrt();
        let cut = cut.map(|v| v / length);
        let qc = q.map(|row| dot(row, cut));
        let width = dot(cut, qc);
        // narrowed down to nothing (or no slope to follow)
        if !(width.is_finite() && width > 1e-18) {
            break;
        }
        let u = qc.map(|v| v / width.sqrt());
        x = std::array::from_fn(|i| x[i] - u[i] / 4.0);
        q = std::array::from_fn(|i| std::array::from_fn(|j| 9.0 / 8.0 * (q[i][j] - 0.5 * u[i] * u[j])));
    }
    best
}

/// The part of a crop to keep, as its centre and scale in the crop's own coordinates ([`crop_fits`]): the crop shrunk
/// about its centre, else the largest part found elsewhere in it, as near that centre as it can slide. `None` when none
/// of at least [`MIN_FIT`] is found.
fn fitting_part(wp: &Warp, crop: &CropGeometry, ow: f64, oh: f64) -> Option<(Point, f64)> {
    let fits = crop_fits(wp, crop, ow, oh);
    let middle = Point::new(0.5, 0.5);
    if fits(middle, 1.0) {
        return Some((middle, 1.0));
    }
    let t = largest_fit(|t| fits(middle, t), 0.0, 1.0, 30);
    if t >= MIN_FIT {
        return Some((middle, t));
    }
    let (mut c, t) = largest_part(wp, crop, ow, oh)?;
    // parts alike in size can lie anywhere along a strip: slide this one back towards the middle, one axis at a time
    for _ in 0..4 {
        for axis in [0, 1] {
            let goal = if axis == 0 { Point::new(middle.x, c.y) } else { Point::new(c.x, middle.y) };
            c = if fits(goal, t) { goal } else { c.lerp(goal, largest_fit(|l| fits(c.lerp(goal, l), t), 0.0, 1.0, 30)) };
        }
    }
    Some((c, t))
}

/// The geometric frame of a render.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    /// Source (EXIF-oriented) dimensions in pixels.
    pub src_w: usize,
    pub src_h: usize,
    /// Dimensions `(w, h)` (px) of the original uncropped photo when the source buffer is a
    /// smaller preview copy ([`crate::SourceInfo::native_size`]); `None` when the source buffer is the original.
    pub native_size: Option<(usize, usize)>,
    /// User orientation (Rotate Left/Right, Flip) on top of the source.
    pub orient: Orientation,
    /// Oriented dimensions.
    pub ow: f64,
    pub oh: f64,
    pub crop: CropGeometry,
    pub flip_h: bool,
    pub flip_v: bool,
    /// Lens corrections / perspective (None = identity).
    pub warp: Option<Warp>,
    /// Set when this frame draws only a window of a larger output (see [`Frame::window`]).
    pub view: Option<ViewWindow>,
    /// Shows the whole photo whatever its crop (the crop tool's view). The crop is not part of
    /// the frame, so dragging it reuses the rendered stages; post-crop effects still follow it.
    pub uncropped: bool,
    /// Mask coordinates are on the photo before the warp ([`Frame::for_mask`],
    /// `lightcraft_develop::Mask::on_photo`); otherwise they are normalized coordinates of this
    /// frame's transformed image, like spots and the crop.
    pub masks_on_photo: bool,
    /// Brush Flow is coverage per brush radius travelled (process V15, [`crate::masks::flow_per_radius`]),
    /// not per dab.
    pub brush_flow_per_radius: bool,
    /// Filter of the area downscale ahead of the bilinear resample ([`Frame::sample`]); see
    /// [`crate::Downscale`].
    pub downscale: Filter,
    /// A brush stroke's edge is feathered as one dab's is (process V16, [`crate::masks::stroke_feather`]).
    pub brush_stroke_feather: bool,
}

/// Where a windowed [`Frame`]'s pixels sit in the full output: its offset and the full output's
/// size, for effects defined by the whole frame (post-crop vignette).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewWindow {
    pub x: f64,
    pub y: f64,
    pub full_w: f64,
    pub full_h: f64,
}

impl Frame {
    pub fn new(src_w: usize, src_h: usize, s: &DevelopSettings, apply_crop: bool) -> Frame {
        Frame::with_lens(src_w, src_h, s, apply_crop, None)
    }

    /// Like [`Frame::new`], with the source's embedded lens corrections (relative to the EXIF-oriented source).
    pub fn with_lens(src_w: usize, src_h: usize, s: &DevelopSettings, apply_crop: bool, lens: Option<&EmbeddedLens>) -> Frame {
        let orient = s.orientation;
        let (ow, oh) = if orient.swaps_axes() { (src_h as f64, src_w as f64) } else { (src_w as f64, src_h as f64) };
        // bounded: a crop from a sidecar or an agent can reach far past the photo (issue #2555)
        let crop = if apply_crop { s.crop.geometry.bounded(ow, oh) } else { CropGeometry::default() };
        let lens = lens.map(|l| reorient_lens(l, orient, src_w as f64, src_h as f64));
        let mut warp = Warp::from_settings(ow, oh, s, lens.as_ref());
        let persp = perspective(s, ow, oh);
        if persp != Homography::IDENTITY
            && let Some(inv) = persp.inverse()
        {
            warp.persp = persp;
            warp.persp_inv = inv;
        }
        let mut f = Frame {
            src_w,
            src_h,
            native_size: None,
            orient,
            ow,
            oh,
            crop,
            // a flip is not part of the crop: the crop tool's uncropped view shows it too
            flip_h: s.crop.flip_h,
            flip_v: s.crop.flip_v,
            warp: (!warp.is_identity()).then_some(warp),
            view: None,
            uncropped: !apply_crop,
            masks_on_photo: false,
            brush_flow_per_radius: crate::masks::flow_per_radius(s),
            downscale: Filter::Mitchell,
            brush_stroke_feather: crate::masks::stroke_feather(s),
        };
        if apply_crop {
            f.constrain_to_image(s.geometry.constrain_crop);
        }
        f
    }

    /// Whether both frames show each pixel of the photo at the same place, crop and flips aside: what a control changes
    /// that only brightens the photo, or has no effect now (its section or the lens profile is off), is the same, and so
    /// are lens warps that move nothing, on their own or by undoing each other. Compared where the warps put a grid of
    /// points, not by their coefficients, and only rounding apart: the smallest change of a slider is a change.
    pub fn same_mapping(&self, other: &Frame) -> bool {
        if (self.orient, self.ow, self.oh) != (other.orient, other.ow, other.oh) {
            return false;
        }
        if self.warp == other.warp {
            return true;
        }
        let identity = Warp::identity(self.ow, self.oh);
        let (a, b) = (self.warp.as_ref().unwrap_or(&identity), other.warp.as_ref().unwrap_or(&identity));
        // above what `f64` arithmetic leaves between equivalent warps, far below any edit of a control
        let near = 1e-9 * self.ow.max(self.oh);
        // (bits first: a broken warp's infinite or NaN positions are the same where both have them)
        let same = |x: f64, y: f64| x.to_bits() == y.to_bits() || (x - y).abs() <= near;
        const N: u32 = 32;
        (0..=N).all(|i| {
            (0..=N).all(|j| {
                let p = Point::new(self.ow * f64::from(i) / f64::from(N), self.oh * f64::from(j) / f64::from(N));
                (0..3).all(|ch| {
                    let (s, t) = (a.to_source(p, ch), b.to_source(p, ch));
                    same(s.x, t.x) && same(s.y, t.y)
                })
            })
        })
    }

    /// The crop "Constrain Crop" stores for `requested` on this frame's warp, perspective included: `requested` shrunk
    /// about its centre until it shows only the photo, or, where no such shrink does (its centre is off the warped
    /// photo), the largest part of it of the same shape found to (`largest_part`). `None` when none of at least the
    /// render's smallest shrink is found: that shrink must not be stored, as the render would shrink it a second time.
    pub fn stored_crop(&self, requested: &CropGeometry) -> Option<Rect> {
        let crop = requested.bounded(self.ow, self.oh);
        let Some(wp) = limiting_warp(self.warp.as_ref(), true) else { return Some(crop.rect) };
        let (about, t) = fitting_part(&wp, &crop, self.ow, self.oh)?;
        if t >= 1.0 {
            return Some(crop.rect);
        }
        let r = crop.rect;
        let centre = Point::new(r.center().x + (about.x - 0.5) * r.width(), r.center().y + (about.y - 0.5) * r.height());
        Some(Rect::from_center(centre, r.width() * t, r.height() * t))
    }

    /// Shrink the crop about its centre until it contains no area outside the warped source. Lens
    /// corrections (profile, embedded camera warp, manual distortion, lateral CA) always do this, as
    /// a corrected lens never shows the blank past the photo's edge (issue #2361); perspective only
    /// with "Constrain Crop" (`with_persp`), so a keystone fix can keep its corners.
    pub(crate) fn constrain_to_image(&mut self, with_persp: bool) {
        let Some(wp) = limiting_warp(self.warp.as_ref(), with_persp) else { return };
        let fits = crop_fits(&wp, &self.crop, self.ow, self.oh);
        let about_centre = |t: f64| fits(Point::new(0.5, 0.5), t);
        if about_centre(1.0) {
            return;
        }
        let t = largest_fit(about_centre, 0.0, 1.0, 30).max(MIN_FIT);
        let r = self.crop.rect;
        self.crop.rect = Rect::from_center(r.center(), r.width() * t, r.height() * t);
    }

    /// The frame the post-crop vignette belongs to, for a `w × h` render of this frame with `s`: an
    /// affine from the render's pixels to that frame's pixels, and its size. It is the whole
    /// output, of which a windowed render is a part, or, in the crop tool's uncropped view, the
    /// crop the edit exports (#3484).
    pub fn vignette_frame(&self, s: &DevelopSettings, w: usize, h: usize) -> (Affine, (f64, f64)) {
        let whole = self.output_vignette_frame(w, h);
        let Some((to_crop, size)) = self.crop_vignette_frame(s, whole.1) else { return whole };
        let a = to_crop * whole.0;
        if a.0.iter().any(|v| !v.is_finite()) {
            return whole;
        }
        (a, size)
    }

    /// The crop tool's [`Frame::vignette_frame`] for the whole `fw × fh` output, not a window of it:
    /// `None` outside the crop tool, or where the crop has no frame.
    pub(crate) fn crop_vignette_frame(&self, s: &DevelopSettings, (fw, fh): (f64, f64)) -> Option<(Affine, (f64, f64))> {
        if !self.uncropped {
            return None;
        }
        let cropped = self.export_crop(s);
        let (cw, ch) = cropped.native_size();
        // a crop with nothing in it has no frame: the vignette stays on the whole photo
        if !(cw > 0.0 && ch > 0.0 && cw.is_finite() && ch.is_finite()) {
            return None;
        }
        // the export counts each side of a crop below a pixel as one (`Frame::aspect`, `fit`):
        // so does its vignette's frame, which keeps the export's shape on the same crop
        let size = (cw.max(1.0), ch.max(1.0));
        // the whole uncropped output → oriented pixels (flips included) → the crop's own pixels
        let to_oriented = Frame { crop: CropGeometry::default(), ..cropped.clone() }.out_to_oriented(fw as usize, fh as usize);
        let a = cropped.crop.output_to_source(self.ow, self.oh, size.0, size.1).inverse()? * to_oriented;
        a.0.iter().all(|v| v.is_finite()).then_some((a, size))
    }

    /// [`Frame::vignette_frame`] of the whole output, of which a windowed `w × h` render is a part.
    pub fn output_vignette_frame(&self, w: usize, h: usize) -> (Affine, (f64, f64)) {
        let (vx, vy, fw, fh) = self.view.map_or((0.0, 0.0, w as f64, h as f64), |v| (v.x, v.y, v.full_w, v.full_h));
        (Affine::translate(Vec2::new(vx, vy)), (fw, fh))
    }

    /// This frame with the crop the cropped render of `s` has ([`crate::frame_for`]): bounded,
    /// shrunk inside the corrected lens (and the perspective with Constrain Crop), and shrunk again
    /// once the automatic lateral CA estimate, which this frame's warp already holds, is added.
    pub(crate) fn export_crop(&self, s: &DevelopSettings) -> Frame {
        let mut f = Frame { crop: s.crop.geometry.bounded(self.ow, self.oh), view: None, uncropped: false, ..self.clone() };
        let estimated = s.optics.remove_ca && s.section_enabled("optics");
        // `Frame::with_lens` constrains before the estimate is added: only the settings' CA then
        if estimated && let Some(w) = f.warp.as_mut() {
            w.ca = Warp::from_settings(self.ow, self.oh, s, None).ca;
        }
        f.constrain_to_image(s.geometry.constrain_crop);
        if estimated {
            f.warp.clone_from(&self.warp);
            f.constrain_to_image(s.geometry.constrain_crop);
        }
        f
    }

    /// Long edge, in pixels, of the whole output this frame draws (its own size unless it is a
    /// window of a larger one): what size-relative effects (noise reduction, edge refinement)
    /// must scale with, so a window matches the same pixels of the whole render.
    pub fn output_long(&self, w: usize, h: usize) -> usize {
        self.view.map_or(w.max(h), |v| v.full_w.max(v.full_h) as usize)
    }

    /// This frame narrowed to `win` of its `full_w × full_h` output: the same mapping, but the
    /// output is only that window (the crop rectangle shrinks to it; flips are as drawn).
    pub fn window(&self, full_w: usize, full_h: usize, win: crate::PixelWindow) -> Frame {
        let (fw, fh) = (full_w.max(1) as f64, full_h.max(1) as f64);
        let (x0, x1) = (win.x as f64 / fw, (win.x + win.w) as f64 / fw);
        let (y0, y1) = (win.y as f64 / fh, (win.y + win.h) as f64 / fh);
        // flips happen on the output before it maps onto the crop: undo them for the range
        let (x0, x1) = if self.flip_h { (1.0 - x1, 1.0 - x0) } else { (x0, x1) };
        let (y0, y1) = if self.flip_v { (1.0 - y1, 1.0 - y0) } else { (y0, y1) };
        let r = self.crop.rect;
        let (rw, rh) = (r.width(), r.height());
        let mut f = self.clone();
        f.crop.rect = Rect { x0: r.x0 + x0 * rw, y0: r.y0 + y0 * rh, x1: r.x0 + x1 * rw, y1: r.y0 + y1 * rh };
        f.view = Some(ViewWindow { x: win.x as f64, y: win.y as f64, full_w: fw, full_h: fh });
        f
    }

    /// Add automatically estimated lateral CA (`[α_R, α_B]`, see [`crate::optics::estimate_lateral_ca`]).
    pub fn add_lateral_ca(&mut self, ca: [f64; 2]) {
        if ca == [0.0; 2] {
            return;
        }
        let w = self.warp.get_or_insert_with(|| Warp::identity(self.ow, self.oh));
        w.ca[0] += ca[0];
        w.ca[2] += ca[1];
    }

    /// Constrain a trial crop when the final pixels are not available to
    /// measure lateral CA. The outermost possible red and blue samples
    /// protect both edges, since the scale is applied about the image centre.
    /// `smallest_edge` is the long edge of the smallest source level that
    /// can supply the estimate. The crop stays in native coordinates.
    pub fn constrain_for_unmeasured_ca(&mut self, with_persp: bool, smallest_edge: usize) {
        self.add_lateral_ca([crate::optics::lateral_ca_bound(self.src_w, self.src_h, smallest_edge); 2]);
        self.constrain_to_image(with_persp);
    }

    /// Map a point of the transformed image (normalized) to the lens-corrected, pre-perspective image (normalized).
    pub fn transformed_to_corrected(&self, p: Point) -> Point {
        match &self.warp {
            Some(w) => {
                let q = w.to_corrected(Point::new(p.x * self.ow, p.y * self.oh));
                Point::new(q.x / self.ow, q.y / self.oh)
            }
            None => p,
        }
    }

    /// Inverse of [`Frame::transformed_to_corrected`].
    pub fn corrected_to_transformed(&self, p: Point) -> Point {
        match &self.warp {
            Some(w) => {
                let q = w.from_corrected(Point::new(p.x * self.ow, p.y * self.oh));
                Point::new(q.x / self.ow, q.y / self.oh)
            }
            None => p,
        }
    }

    /// Aspect ratio (w/h) of the output. A crop narrower than a source pixel (or of no size, from
    /// an agent or a sidecar) counts each side as one pixel, so the aspect stays finite: 0/0 made
    /// it NaN, and the loupe laid the photo out at a NaN size.
    pub fn aspect(&self) -> f64 {
        let r = self.crop.rect_px(self.ow, self.oh);
        r.width().max(1.0) / r.height().max(1.0)
    }

    /// Size of the (cropped) output at the source's own resolution, in pixels.
    pub fn native_size(&self) -> (f64, f64) {
        let r = self.crop.rect_px(self.ow, self.oh);
        (r.width(), r.height())
    }

    pub fn fit(&self, max_w: usize, max_h: usize) -> (usize, usize) {
        let a = self.aspect();
        let (mw, mh) = (max_w.max(1) as f64, max_h.max(1) as f64);
        // a box that is already this aspect up to rounding (an export size) is the size: fitting
        // into it again rounds twice and can lose a pixel of the edge that was asked for.
        if (mw - 0.5) / a <= mh + 0.5 && (mw + 0.5) / a >= mh - 0.5 {
            return (max_w.max(1), max_h.max(1));
        }
        let (w, h) = if mw / mh > a { (mh * a, mh) } else { (mw, mw / a) };
        ((w.round() as usize).max(1), (h.round() as usize).max(1))
    }

    /// Output pixels per unit of the oriented image's long edge.
    pub fn px_per_long(&self, out_w: usize) -> f64 {
        let r = self.crop.rect_px(self.ow, self.oh);
        out_w as f64 / r.width() * self.ow.max(self.oh)
    }

    /// Affine from output pixel coordinates to oriented-image pixel coordinates.
    pub fn out_to_oriented(&self, out_w: usize, out_h: usize) -> Affine {
        let (w, h) = (out_w as f64, out_h as f64);
        let mut flip = Affine::IDENTITY;
        if self.flip_h {
            flip = Affine([-1.0, 0.0, 0.0, 1.0, w, 0.0]) * flip;
        }
        if self.flip_v {
            flip = Affine([1.0, 0.0, 0.0, -1.0, 0.0, h]) * flip;
        }
        self.crop.output_to_source(self.ow, self.oh, w, h) * flip
    }

    /// Map an output pixel to normalized oriented-image coordinates (0..1).
    pub fn out_to_norm(&self, out_w: usize, out_h: usize) -> Affine {
        Affine::scale(1.0 / self.ow, 1.0 / self.oh) * self.out_to_oriented(out_w, out_h)
    }

    /// Normalized oriented coords → output pixel (inverse of `out_to_norm`).
    pub fn norm_to_out(&self, out_w: usize, out_h: usize) -> Affine {
        self.out_to_norm(out_w, out_h).inverse().unwrap_or(Affine::IDENTITY)
    }

    /// This frame for evaluating mask `m`: whether its coordinates are on the photo before the
    /// warp ([`lightcraft_develop::Mask::on_photo`]).
    pub fn for_mask(&self, on_photo: bool) -> std::borrow::Cow<'_, Frame> {
        if self.masks_on_photo == on_photo {
            std::borrow::Cow::Borrowed(self)
        } else {
            std::borrow::Cow::Owned(Frame { masks_on_photo: on_photo, ..self.clone() })
        }
    }

    /// The warp mask coordinates go through: the lens / perspective warp when masks are on the
    /// photo and the warp moves pixels, else none (mask coordinates are then this frame's
    /// normalized coordinates).
    pub fn mask_warp(&self) -> Option<&Warp> {
        self.warp.as_ref().filter(|w| self.masks_on_photo && w.moves_pixels())
    }

    /// Output pixel → mask coordinates (see [`Frame::masks_on_photo`]).
    pub fn out_to_mask(&self, out_w: usize, out_h: usize) -> MaskMap {
        MaskMap {
            o2t: self.out_to_oriented(out_w, out_h),
            to_norm: self.out_to_norm(out_w, out_h),
            ow: self.ow,
            oh: self.oh,
            warp: self.mask_warp().cloned(),
        }
    }

    /// Mask coordinates → output pixel (the inverse of [`Frame::out_to_mask`]); `None` for a
    /// point the warp can't invert (far outside a strong one), which has no place in the output.
    pub fn mask_to_out(&self, out_w: usize, out_h: usize) -> impl Fn(Point) -> Option<Point> + use<> {
        let to_out = self.norm_to_out(out_w, out_h);
        let (warp, ow, oh) = (self.mask_warp().cloned(), self.ow, self.oh);
        move |n: Point| match &warp {
            Some(w) => w.from_source(Point::new(n.x * ow, n.y * oh)).map(|t| to_out.apply(Point::new(t.x / ow, t.y / oh))),
            None => Some(to_out.apply(n)),
        }
    }

    /// Normalized coordinates of this frame's transformed image → mask coordinates.
    pub fn norm_to_mask(&self, n: Point) -> Point {
        match self.mask_warp() {
            Some(w) => {
                let s = w.to_source(Point::new(n.x * self.ow, n.y * self.oh), 1);
                Point::new(s.x / self.ow, s.y / self.oh)
            }
            None => n,
        }
    }

    /// Mask coordinates → normalized coordinates of this frame's transformed image.
    pub fn mask_to_norm(&self, n: Point) -> Point {
        mask_to_norm(self.mask_warp(), self.ow, self.oh, n)
    }

    /// Convert normalized oriented coordinates to "long-edge units" (isotropic), used by mask shapes.
    pub fn norm_to_long(&self, p: Point) -> Point {
        let l = self.ow.max(self.oh);
        Point::new(p.x * self.ow / l, p.y * self.oh / l)
    }

    /// How [`Frame::sample`] resamples a (EXIF-oriented) source of `src_w × src_h` into `w × h`.
    pub fn sample_plan(&self, src_w: usize, src_h: usize, w: usize, h: usize) -> SamplePlan {
        let (ow, oh) = if self.orient.swaps_axes() { (src_h, src_w) } else { (src_w, src_h) };
        let crop_px = self.crop.rect_px(self.ow, self.oh);
        // the larger of the two axes' reductions: the prefilter then takes every axis at least as small
        // as its output needs, so the bilinear pass after it never minifies (and aliases) either one
        let k = (crop_px.width() / w as f64).max(crop_px.height() / h as f64);
        // Sharp exports use their selected filter for every downscale; keep smooth previews' threshold.
        let threshold = if self.downscale == Filter::Lanczos3 { 1.0 } else { 1.25 };
        let prefilter = (k > threshold).then(|| (((ow as f64 / k).round() as usize).max(1), ((oh as f64 / k).round() as usize).max(1)));
        let (bw, bh) = prefilter.unwrap_or((ow, oh));
        let (sx, sy) = (bw as f64 / ow as f64, bh as f64 / oh as f64);
        let mode = if self.warp.is_some() {
            SampleMode::Warp(self.out_to_oriented(w, h))
        } else if self.crop.is_identity() && !self.flip_h && !self.flip_v && bw == w && bh == h {
            SampleMode::Copy
        } else {
            SampleMode::Affine(Affine::scale(sx, sy) * self.out_to_oriented(w, h))
        };
        SamplePlan { ow, oh, prefilter, sx, sy, mode }
    }

    /// Sample the source into a `w × h` output buffer: orientation, crop, rotation, flips — one
    /// bilinear resample from a pre-filtered (area-downscaled) copy, so minification never aliases.
    pub fn sample(&self, src: &Rgb32f, w: usize, h: usize) -> Rgb32f {
        let oriented = if self.orient == Orientation::Normal { None } else { Some(src.oriented(self.orient)) };
        let o = oriented.as_ref().unwrap_or(src);
        let plan = self.sample_plan(src.width, src.height, w, h);
        let base = match plan.prefilter {
            Some((nw, nh)) => std::borrow::Cow::Owned(resize(o, nw, nh, self.downscale)),
            None => std::borrow::Cow::Borrowed(o),
        };
        self.sample_base(base, plan, w, h)
    }

    /// [`Frame::sample`] of each of `windows` of this frame at its `full_w × full_h` output size: the
    /// same pixels, with the source oriented and prefiltered once for all of them rather than per window.
    pub fn sample_windows(&self, src: &Rgb32f, full_w: usize, full_h: usize, windows: &[crate::PixelWindow]) -> Vec<Rgb32f> {
        self.window_sampler(src).sample(full_w, full_h, windows)
    }

    /// The source of [`Frame::sample_windows`], oriented once and kept for several batches of windows.
    pub fn window_sampler<'a>(&'a self, src: &'a Rgb32f) -> WindowSampler<'a> {
        self.window_sampler_with_alpha(src, None)
    }

    /// The oriented colour and alpha, with matching prefilters for both.
    pub(crate) fn window_sampler_with_alpha<'a>(&'a self, src: &'a Rgb32f, alpha: Option<&'a Plane>) -> WindowSampler<'a> {
        let oriented =
            if self.orient == Orientation::Normal { std::borrow::Cow::Borrowed(src) } else { std::borrow::Cow::Owned(src.oriented(self.orient)) };
        let alpha = alpha.map(|a| {
            if self.orient == Orientation::Normal { std::borrow::Cow::Borrowed(a) } else { std::borrow::Cow::Owned(a.oriented(self.orient)) }
        });
        WindowSampler { frame: self, src_size: (src.width, src.height), oriented, alpha, bases: Vec::new() }
    }

    /// Where [`Frame::sample`] into a `w × h` output reads each plane of an output pixel from, in pixels of
    /// the `src_w × src_h` source. `None` when its reads are not single source points: a turned source, or
    /// a prefiltered (downscaled) one.
    pub fn source_map(&self, src_w: usize, src_h: usize, w: usize, h: usize) -> Option<SourceMap> {
        if self.orient != Orientation::Normal {
            return None;
        }
        let plan = self.sample_plan(src_w, src_h, w, h);
        if plan.prefilter.is_some() {
            return None;
        }
        Some(SourceMap { plan, warp: self.warp.clone() })
    }

    /// The sampling of [`Frame::sample`] from the oriented, prefiltered source `base`.
    fn sample_base(&self, base: std::borrow::Cow<'_, Rgb32f>, plan: SamplePlan, w: usize, h: usize) -> Rgb32f {
        let affine = |xf: Affine| {
            let mut out = Rgb32f::new(w, h);
            par_rows(&mut out.data, w, |y, row| {
                for (x, px) in row.iter_mut().enumerate() {
                    let p = xf.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
                    *px = base.sample_bilinear(p.x as f32, p.y as f32);
                }
            });
            out
        };
        match (plan.mode, self.warp.as_ref()) {
            (SampleMode::Copy, _) => base.into_owned(),
            (SampleMode::Warp(o2t), Some(warp)) => sample_warped(&base, plan.sx, plan.sy, warp, o2t, w, h),
            // `sample_plan` plans a warp only when there is one; without it the same mapping is affine
            (SampleMode::Warp(o2t), None) => affine(Affine::scale(plan.sx, plan.sy) * o2t),
            (SampleMode::Affine(xf), _) => affine(xf),
        }
    }

    /// [`Self::sample`] of a source flattened onto white (`lightcraft_codecs::to_working`) together
    /// with its straight alpha `alpha` (the source's size), for an output that keeps transparency
    /// (issue #2976). Colour and alpha are resampled with the same weights, and each output pixel
    /// is unflattened after that, so the colour comes out alpha-weighted: no white from transparent
    /// pixels is mixed into edges. Lens corrections: red and blue are unflattened with the alpha at
    /// their own (chromatic aberration) positions, the output alpha follows green, and the vignette
    /// gain applies to the unflattened colour. What the mapping brings in from outside the source
    /// has alpha 0. Returns the straight colour and its alpha.
    pub fn sample_with_alpha(&self, src: &Rgb32f, alpha: &Plane, w: usize, h: usize) -> (Rgb32f, Plane) {
        let orient = |i: &Rgb32f| if self.orient == Orientation::Normal { None } else { Some(i.oriented(self.orient)) };
        let (oriented, oriented_a) = (orient(src), if self.orient == Orientation::Normal { None } else { Some(alpha.oriented(self.orient)) });
        let (o, oa) = (oriented.as_ref().unwrap_or(src), oriented_a.as_ref().unwrap_or(alpha));
        let plan = self.sample_plan(src.width, src.height, w, h);
        let (base, base_a) = match plan.prefilter {
            Some((nw, nh)) => {
                (std::borrow::Cow::Owned(resize(o, nw, nh, self.downscale)), std::borrow::Cow::Owned(resize(oa, nw, nh, self.downscale)))
            }
            None => (std::borrow::Cow::Borrowed(o), std::borrow::Cow::Borrowed(oa)),
        };
        self.sample_alpha_base(&base, &base_a, plan, w, h)
    }

    fn sample_alpha_base(&self, base: &Rgb32f, base_a: &Plane, plan: SamplePlan, w: usize, h: usize) -> (Rgb32f, Plane) {
        // colour and alpha side by side, so one pass fills both
        let mut both: Vec<[f32; 4]> = vec![[0.0; 4]; w.saturating_mul(h)];
        let affine = |both: &mut Vec<[f32; 4]>, xf: Affine| {
            par_rows(both, w, |y, row| {
                for (x, px) in row.iter_mut().enumerate() {
                    let p = xf.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
                    let a = alpha_at(base_a, p.x as f32, p.y as f32);
                    let v = base.sample_bilinear(p.x as f32, p.y as f32).map(|f| unflatten(f, a));
                    *px = [v[0], v[1], v[2], a];
                }
            });
        };
        match (plan.mode, self.warp.as_ref()) {
            (SampleMode::Copy, _) => {
                for ((px, v), &a) in both.iter_mut().zip(&base.data).zip(&base_a.data) {
                    let v = v.map(|f| unflatten(f, a));
                    *px = [v[0], v[1], v[2], a];
                }
            }
            (SampleMode::Warp(o2t), Some(wp)) => {
                let (per_channel, gain) = (wp.per_channel(), wp.has_gain());
                let (sx, sy) = (plan.sx, plan.sy);
                par_rows(&mut both, w, |y, row| {
                    for (x, px) in row.iter_mut().enumerate() {
                        let Some((c, g)) = wp.frame(&o2t, x, y) else {
                            *px = [BLANK[0], BLANK[1], BLANK[2], 0.0];
                            continue;
                        };
                        // (inside the frame: the warp has decided the point shows the image)
                        let (gx, gy) = ((g.x * sx) as f32, (g.y * sy) as f32);
                        let a = bilinear(base_a, gx, gy);
                        let mut v = base.sample_bilinear(gx, gy).map(|f| unflatten(f, a));
                        if per_channel {
                            for ch in [0usize, 2] {
                                let q = wp.corrected_to_source(c, ch);
                                let (qx, qy) = ((q.x * sx) as f32, (q.y * sy) as f32);
                                v[ch] = unflatten(base.sample_bilinear(qx, qy)[ch], bilinear(base_a, qx, qy));
                            }
                        }
                        if gain {
                            let k = wp.gain(g);
                            v = v.map(|c| c * k);
                        }
                        *px = [v[0], v[1], v[2], a];
                    }
                });
            }
            // `sample_plan` plans a warp only when there is one; without it the same mapping is affine
            (SampleMode::Warp(o2t), None) => affine(&mut both, Affine::scale(plan.sx, plan.sy) * o2t),
            (SampleMode::Affine(xf), _) => affine(&mut both, xf),
        }
        let mut img = Rgb32f::new(w, h);
        let mut a = Plane::new(w, h);
        for ((p, o), px) in img.data.iter_mut().zip(a.data.iter_mut()).zip(&both) {
            *p = [px[0], px[1], px[2]];
            // The prefilter can ring a little past 0 and 1.
            *o = if px[3].is_finite() { px[3].clamp(0.0, 1.0) } else { 0.0 };
        }
        (img, a)
    }

    /// The crop rectangle as a quad in normalized oriented coordinates (for overlays).
    pub fn crop_quad_norm(&self) -> [Point; 4] {
        let r = self.crop.rect_px(self.ow, self.oh);
        let back = Affine::rotate_about(-self.crop.angle.to_radians(), Point::new(self.ow / 2.0, self.oh / 2.0));
        r.corners().map(|p| {
            let q = back.apply(p);
            Point::new(q.x / self.ow, q.y / self.oh)
        })
    }
}

/// A source prepared for sampling windows of one frame ([`Frame::window_sampler`]): oriented once, with
/// the prefiltered copies it has needed so far, so batch after batch of windows reuses them.
pub struct WindowSampler<'a> {
    frame: &'a Frame,
    src_size: (usize, usize),
    oriented: std::borrow::Cow<'a, Rgb32f>,
    alpha: Option<std::borrow::Cow<'a, Plane>>,
    bases: Vec<WindowBase>,
}

struct WindowBase {
    size: (usize, usize),
    rgb: Rgb32f,
    alpha: Option<Plane>,
}

impl WindowSampler<'_> {
    /// [`Frame::sample`] of each of `windows` of the frame at its `full_w × full_h` output size.
    pub fn sample(&mut self, full_w: usize, full_h: usize, windows: &[crate::PixelWindow]) -> Vec<Rgb32f> {
        self.sample_with_alpha(full_w, full_h, windows).into_iter().map(|(rgb, _)| rgb).collect()
    }

    pub(crate) fn sample_with_alpha(&mut self, full_w: usize, full_h: usize, windows: &[crate::PixelWindow]) -> Vec<(Rgb32f, Option<Plane>)> {
        let (frame, (src_w, src_h)) = (self.frame, self.src_size);
        let plans: Vec<(Frame, SamplePlan)> = windows
            .iter()
            .map(|t| {
                let f = if (t.w, t.h) == (full_w, full_h) { frame.clone() } else { frame.window(full_w, full_h, *t) };
                let plan = f.sample_plan(src_w, src_h, t.w, t.h);
                (f, plan)
            })
            .collect();
        for dims in plans.iter().filter_map(|p| p.1.prefilter) {
            if !self.bases.iter().any(|b| b.size == dims) {
                self.bases.push(WindowBase {
                    size: dims,
                    rgb: resize(&self.oriented, dims.0, dims.1, frame.downscale),
                    alpha: self.alpha.as_deref().map(|a| resize(a, dims.0, dims.1, frame.downscale)),
                });
            }
        }
        let (o, bases) = (&*self.oriented, &self.bases);
        plans
            .into_iter()
            .zip(windows)
            .map(|((f, plan), t)| {
                let (base, alpha) = match plan.prefilter.and_then(|dims| bases.iter().find(|b| b.size == dims)) {
                    Some(b) => (&b.rgb, b.alpha.as_ref()),
                    None => (o, self.alpha.as_deref()),
                };
                if let Some(alpha) = alpha {
                    let (img, alpha) = f.sample_alpha_base(base, alpha, plan, t.w, t.h);
                    (img, Some(alpha))
                } else {
                    (f.sample_base(std::borrow::Cow::Borrowed(base), plan, t.w, t.h), None)
                }
            })
            .collect()
    }
}

/// Mask coordinates `n` (on the photo before `warp`, normalized to `ow × oh`) → normalized
/// transformed coordinates. A point the warp can't invert (far outside a strong one) stays put.
fn mask_to_norm(warp: Option<&Warp>, ow: f64, oh: f64, n: Point) -> Point {
    match warp.and_then(|w| w.from_source(Point::new(n.x * ow, n.y * oh))) {
        Some(t) => Point::new(t.x / ow, t.y / oh),
        None => n,
    }
}

/// Output pixel → mask coordinates of a frame ([`Frame::out_to_mask`]).
#[derive(Clone, Debug)]
pub struct MaskMap {
    /// Output px → transformed px, and → normalized transformed coordinates.
    o2t: Affine,
    to_norm: Affine,
    ow: f64,
    oh: f64,
    warp: Option<Warp>,
}

impl MaskMap {
    /// The mask coordinates at output position `p` (px; pixel centres at `x + 0.5`).
    #[inline]
    pub fn apply(&self, p: Point) -> Point {
        match &self.warp {
            Some(w) => {
                let s = w.to_source(self.o2t.apply(p), 1);
                Point::new(s.x / self.ow, s.y / self.oh)
            }
            None => self.to_norm.apply(p),
        }
    }
}

/// Output pixel → the source position each plane is read from ([`Frame::source_map`]).
#[derive(Clone, Debug)]
pub struct SourceMap {
    plan: SamplePlan,
    warp: Option<Warp>,
}

impl SourceMap {
    /// Where plane `ch` of output pixel `(x, y)` is read from, in source pixels (pixel centres at `.5`);
    /// `None` where the output shows no photo.
    pub fn at(&self, x: usize, y: usize, ch: usize) -> Option<Point> {
        let centre = Point::new(x as f64 + 0.5, y as f64 + 0.5);
        let (sx, sy) = (self.plan.sx, self.plan.sy);
        match (&self.plan.mode, self.warp.as_ref()) {
            (SampleMode::Copy, _) => Some(centre),
            (SampleMode::Warp(o2t), Some(wp)) => {
                let (c, g) = wp.frame(o2t, x, y)?;
                let q = if ch != 1 && wp.per_channel() { wp.corrected_to_source(c, ch) } else { g };
                Some(Point::new(q.x * sx, q.y * sy))
            }
            (SampleMode::Warp(o2t), None) => Some((Affine::scale(sx, sy) * *o2t).apply(centre)),
            (SampleMode::Affine(xf), _) => Some(xf.apply(centre)),
        }
    }

    /// Whether every plane of every pixel is read from the same pixel of the source.
    pub fn is_identity(&self) -> bool {
        matches!(self.plan.mode, SampleMode::Copy)
    }
}

/// How a render resamples its source (see [`Frame::sample_plan`]).
#[derive(Clone, Debug)]
pub struct SamplePlan {
    /// Oriented source size.
    pub ow: usize,
    pub oh: usize,
    /// Size of the prefilter ([`Frame::downscale`]: area downscale before the bilinear resample), if any.
    pub prefilter: Option<(usize, usize)>,
    /// Oriented-source px → prefiltered px.
    pub sx: f64,
    pub sy: f64,
    pub mode: SampleMode,
}

#[derive(Clone, Debug)]
pub enum SampleMode {
    /// The (prefiltered) oriented source is the output.
    Copy,
    /// Bilinear through this affine (output px → prefiltered px).
    Affine(Affine),
    /// Through the warp; the affine maps output px → transformed px.
    Warp(Affine),
}

/// The perspective homography of the settings (Upright, then the manual Transform sliders), lens-corrected →
/// transformed, in centred coordinates.
pub fn perspective(s: &DevelopSettings, ow: f64, oh: f64) -> Homography {
    if !s.section_enabled("geometry") {
        return Homography::IDENTITY;
    }
    crate::transform::manual(&s.geometry).mul(&crate::upright::homography(&s.geometry, ow, oh))
}

/// One resample through the warp: `o2t` maps output px → transformed px, the warp maps those to source px
/// (scaled by `sx, sy` into `base`).
fn sample_warped(base: &Rgb32f, sx: f64, sy: f64, wp: &Warp, o2t: Affine, w: usize, h: usize) -> Rgb32f {
    let per_channel = wp.per_channel();
    let gain = wp.has_gain();
    let mut out = Rgb32f::new(w, h);
    par_rows(&mut out.data, w, |y, row| {
        for (x, px) in row.iter_mut().enumerate() {
            let Some((c, g)) = wp.frame(&o2t, x, y) else {
                *px = BLANK;
                continue;
            };
            let mut v = base.sample_bilinear((g.x * sx) as f32, (g.y * sy) as f32);
            if per_channel {
                for ch in [0usize, 2] {
                    let q = wp.corrected_to_source(c, ch);
                    v[ch] = base.sample_bilinear((q.x * sx) as f32, (q.y * sy) as f32)[ch];
                }
            }
            if gain {
                let k = wp.gain(g);
                v = v.map(|c| c * k);
            }
            *px = v;
        }
    });
    out
}

/// Alpha below this keeps the white a pixel was flattened onto ([`unflatten`]).
const VISIBLE: f32 = 1.0 / 1024.0;

/// Whether a pixel of alpha `a` shows enough to have a colour of its own.
#[inline]
pub(crate) fn visible(a: f32) -> bool {
    a.is_finite() && a >= VISIBLE
}

/// How far a pixel of alpha `a` counts where the light of a photo is measured, besides that alpha: not at all where it has no
/// colour of its own, and in full from four times [`VISIBLE`], just under the least alpha an 8-bit file holds.
pub(crate) fn counted(a: f32) -> f32 {
    if !visible(a) {
        return 0.0;
    }
    let t = ((a / VISIBLE - 1.0) / 3.0).min(1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Rings [`bleed_colour`] fills: enough for output sharpening and small-radius detail (issue
/// #3127 tracks the wide-radius stages).
pub(crate) const BLEED_RINGS: usize = 32;

/// Replace the white hidden under the transparent pixels around the visible ones with their
/// colour, so that stages that read neighbouring pixels don't mix it into edges. Ring by ring from
/// the visible pixels, at most [`BLEED_RINGS`], each pixel gets the average of its 8 neighbours
/// that had a colour before its ring. Visible pixels and `alpha` stay as they are.
pub(crate) fn bleed_colour(img: &mut Rgb32f, alpha: &Plane) {
    let (w, h, n) = (img.width, img.height, img.data.len());
    if (alpha.width, alpha.height) != (w, h) || alpha.data.len() != n || w.checked_mul(h) != Some(n) {
        return;
    }
    let mut coloured: Vec<bool> = alpha.data.iter().map(|&a| visible(a)).collect();
    if !coloured.contains(&true) || !coloured.contains(&false) {
        return;
    }
    let neighbours = move |i: usize| {
        let (x, y) = (i % w, i / w);
        (y.saturating_sub(1)..=(y + 1).min(h - 1))
            .flat_map(move |ny| (x.saturating_sub(1)..=(x + 1).min(w - 1)).map(move |nx| ny * w + nx))
            .filter(move |&j| j != i)
    };
    // the pixels already coloured or waiting in a ring
    let mut queued = coloured.clone();
    let mut ring: Vec<usize> = (0..n).filter(|&i| !coloured[i] && neighbours(i).any(|j| coloured[j])).collect();
    for &i in &ring {
        queued[i] = true;
    }
    for _ in 0..BLEED_RINGS {
        if ring.is_empty() {
            break;
        }
        // all of the ring from the state before it, so the order within it doesn't matter
        let fills: Vec<[f32; 3]> = ring
            .iter()
            .map(|&i| {
                let (mut sum, mut count) = ([0.0f32; 3], 0.0f32);
                for j in neighbours(i).filter(|&j| coloured[j]) {
                    let v = img.data[j];
                    sum = [sum[0] + v[0], sum[1] + v[1], sum[2] + v[2]];
                    count += 1.0;
                }
                sum.map(|c| c / count.max(1.0))
            })
            .collect();
        let mut next = Vec::new();
        for (&i, fill) in ring.iter().zip(fills) {
            img.data[i] = fill;
            coloured[i] = true;
            for j in neighbours(i) {
                if !queued[j] {
                    queued[j] = true;
                    next.push(j);
                }
            }
        }
        ring = next;
    }
}

/// Undo the flatten onto white (`f = c·a + (1 − a)` in linear light) of a value resampled with
/// its alpha `a` (both with the same weights, so the result is the alpha-weighted colour). Pixels
/// with almost no alpha keep the white: their colour is not recoverable. A prefilter's signed lobes
/// next to an edge, divided by a small alpha, would over- and undershoot, so the colour is kept
/// within what the flattened value allows: not below its own negative part (0 for a positive `f`;
/// an opaque pixel's negative working-space channel, `a == 1`, passes through unchanged), and not
/// above the larger of `f` and 1 (the divide can't invent a colour brighter than the flattened
/// value or white; at `a == 1` the result is `f`).
#[inline]
fn unflatten(f: f32, a: f32) -> f32 {
    if visible(a) { ((f - (1.0 - a)) / a).max(f.min(0.0)).min(f.max(1.0)) } else { f }
}

/// Bilinear alpha at pixel coordinates `(x, y)` of `a`; 0 off the image, which (as for a warp,
/// `Warp::edges`) has a half-pixel margin, where its edge pixels extend.
fn alpha_at(a: &Plane, x: f32, y: f32) -> f32 {
    const MARGIN: f32 = 0.5;
    let (w, h) = (a.width as f32, a.height as f32);
    if !(x >= -MARGIN && y >= -MARGIN && x <= w + MARGIN && y <= h + MARGIN) {
        return 0.0;
    }
    bilinear(a, x, y)
}

/// Bilinear sample of `a` at pixel coordinates `(x, y)`, with the weights of
/// `Rgb32f::sample_bilinear` at the same point (the edge pixel past the edge); 0 for an empty
/// plane or a coordinate that is not finite.
pub(crate) fn bilinear(a: &Plane, x: f32, y: f32) -> f32 {
    if a.data.is_empty() || !x.is_finite() || !y.is_finite() {
        return 0.0;
    }
    let fx = x.clamp(-1.0, a.width as f32 + 1.0) - 0.5;
    let fy = y.clamp(-1.0, a.height as f32 + 1.0) - 0.5;
    let (x0, y0) = (fx.floor(), fy.floor());
    let (tx, ty) = (fx - x0, fy - y0);
    let (x0, y0) = (x0 as isize, y0 as isize);
    let (p, q, r, t) = (a.get_clamped(x0, y0), a.get_clamped(x0 + 1, y0), a.get_clamped(x0, y0 + 1), a.get_clamped(x0 + 1, y0 + 1));
    let top = p + (q - p) * tx;
    let bot = r + (t - r) * tx;
    top + (bot - top) * ty
}

/// Whole-image rectangle in normalized coordinates.
pub const FULL: Rect = Rect::UNIT;

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue #2555: a turned crop rect of 0..1000 (from a sidecar or an agent) made the native size
    /// of a 6000 × 4000 photo ~2.4·10¹³ pixels, which a full-size export allocated.
    #[test]
    fn a_crop_far_past_the_photo_keeps_the_native_size_near_the_source() {
        let mut s = DevelopSettings::default();
        s.crop.geometry = lightcraft_geom::CropGeometry { rect: lightcraft_geom::Rect::new(0.0, 0.0, 1000.0, 1000.0), angle: 5.0 };
        let (w, h) = crate::native_output_size(6000, 4000, &s);
        assert!(w <= 12_000.0 && h <= 8_000.0, "{w} x {h}");
        // an untouched photo is its own size
        assert_eq!(crate::native_output_size(6000, 4000, &DevelopSettings::default()), (6000.0, 4000.0));
    }

    /// An Offset that takes the crop's centre off the photo: Constrain Crop stores a part of the crop that is on it,
    /// and the render keeps that part as stored, down to a strip just as tall as the smallest part.
    #[test]
    fn a_crop_stored_past_an_offset_is_the_one_rendered() {
        let mut s = DevelopSettings::default();
        s.geometry.constrain_crop = true;
        // what is left of an 8000 × 2000 photo at the top: 990, 50 and 40 px (2% of its height)
        for offset_y in [50.5, 97.5, 98.0] {
            s.geometry.offset_y = offset_y;
            s.crop.geometry.rect = Rect::UNIT;
            let rect = Frame::new(8000, 2000, &s, false).stored_crop(&s.crop.geometry).unwrap();
            // in the middle of the strip, as near the crop's centre as it can be
            assert!((rect.center().x - 0.5).abs() < 1e-3 && rect.center().y < 0.5, "{offset_y}: {rect:?}");
            s.crop.geometry.rect = rect;
            let drawn = Frame::new(8000, 2000, &s, true).crop.rect;
            let apart = [drawn.x0 - rect.x0, drawn.y0 - rect.y0, drawn.x1 - rect.x1, drawn.y1 - rect.y1];
            assert!(apart.iter().all(|d| d.abs() < 1e-6), "{offset_y}: stored {rect:?}, drawn {drawn:?}");
        }
        // less than the smallest part is left
        s.geometry.offset_y = 98.5;
        assert_eq!(Frame::new(8000, 2000, &s, false).stored_crop(&CropGeometry::default()), None);
    }

    #[test]
    fn default_frame_is_identity() {
        let s = DevelopSettings::default();
        let f = Frame::new(300, 200, &s, true);
        assert_eq!(f.fit(3000, 3000), (3000, 2000));
        let m = f.out_to_norm(300, 200);
        let p = m.apply(Point::new(150.0, 100.0));
        assert!((p.x - 0.5).abs() < 1e-9 && (p.y - 0.5).abs() < 1e-9);
        assert!((f.px_per_long(300) - 300.0).abs() < 1e-9);
    }

    #[test]
    fn sharp_downscale_filters_mild_reductions_and_native_size_stays_identical() {
        let src = Rgb32f::from_fn(100, 100, |x, y| [((x + y) % 2) as f32; 3]);
        for filter in [Filter::Mitchell, Filter::Lanczos3] {
            let mut f = Frame::new(100, 100, &DevelopSettings::default(), true);
            f.downscale = filter;
            let edge = if filter == Filter::Lanczos3 { 90 } else { 70 };
            assert_eq!(f.sample_plan(100, 100, edge, edge).prefilter, Some((edge, edge)));
            assert_eq!(f.sample(&src, edge, edge).data, resize(&src, edge, edge, filter).data);
            if filter == Filter::Mitchell {
                assert_eq!(f.sample_plan(100, 100, 90, 90).prefilter, None);
            }
            assert_eq!(f.sample_plan(100, 100, 100, 100).prefilter, None);
            assert_eq!(f.sample(&src, 100, 100).data, src.data);
            assert_eq!(f.sample_plan(100, 100, 110, 110).prefilter, None);
        }
    }

    #[test]
    fn rotation_swaps_aspect() {
        let s = DevelopSettings { orientation: Orientation::Rotate90, ..Default::default() };
        let f = Frame::new(300, 200, &s, true);
        assert_eq!(f.fit(1000, 1000), (667, 1000));
    }

    #[test]
    fn crop_changes_aspect_and_mapping() {
        let mut s = DevelopSettings::default();
        s.crop.geometry.rect = Rect::new(0.5, 0.0, 1.0, 1.0);
        let f = Frame::new(400, 200, &s, true);
        assert_eq!(f.fit(1000, 1000), (1000, 1000));
        let p = f.out_to_norm(100, 100).apply(Point::new(0.0, 0.0));
        assert!((p.x - 0.5).abs() < 1e-9 && p.y.abs() < 1e-9);
        let back = f.norm_to_out(100, 100).apply(Point::new(0.75, 0.5));
        assert!((back.x - 50.0).abs() < 1e-6 && (back.y - 50.0).abs() < 1e-6);
    }

    /// A crop of no size (or under a pixel wide) gave a NaN or infinite aspect; each side now
    /// counts as at least one source pixel.
    #[test]
    fn degenerate_crops_have_a_finite_aspect() {
        let mut s = DevelopSettings::default();
        for (rect, want) in [
            (Rect::new(0.5, 0.5, 0.5, 0.5), 1.0),
            (Rect::new(0.0, 0.0, 1e-9, 1.0), 1.0 / 200.0),
            (Rect::new(0.0, 0.5, 1.0, 0.5), 400.0),
            (Rect::new(0.25, 0.0, 0.75, 1.0), 1.0),
        ] {
            s.crop.geometry.rect = rect;
            let f = Frame::new(400, 200, &s, true);
            assert!((f.aspect() - want).abs() < 1e-9, "{rect:?}: {}", f.aspect());
            let (w, h) = f.fit(1000, 1000);
            assert!((1..=1000).contains(&w) && (1..=1000).contains(&h), "{rect:?}: {w}×{h}");
        }
    }

    #[test]
    fn flip_mirrors() {
        let mut s = DevelopSettings::default();
        s.crop.flip_h = true;
        let src = Rgb32f::from_fn(4, 1, |x, _| [x as f32, 0.0, 0.0]);
        let f = Frame::new(4, 1, &s, true);
        let out = f.sample(&src, 4, 1);
        assert!((out.get(0, 0)[0] - 3.0).abs() < 1e-5);
        assert!((out.get(3, 0)[0] - 0.0).abs() < 1e-5);
    }

    /// The crop tool's uncropped frame keeps the flips: Flip H / Flip V show while cropping, and
    /// screen points map back through the mirror (the crop box is drawn and dragged right).
    #[test]
    fn uncropped_frame_keeps_the_flips() {
        let mut s = DevelopSettings::default();
        s.crop.flip_h = true;
        s.crop.flip_v = true;
        s.crop.geometry.rect = Rect::new(0.1, 0.2, 0.6, 0.9);
        let src = Rgb32f::from_fn(4, 2, |x, y| [x as f32, y as f32, 0.0]);
        let f = Frame::new(4, 2, &s, false);
        let out = f.sample(&src, 4, 2);
        assert!((out.get(0, 0)[0] - 3.0).abs() < 1e-5 && (out.get(0, 0)[1] - 1.0).abs() < 1e-5, "{:?}", out.get(0, 0));
        assert!((out.get(3, 1)[0] - 0.0).abs() < 1e-5 && (out.get(3, 1)[1] - 0.0).abs() < 1e-5, "{:?}", out.get(3, 1));
        // the whole image, mirrored: output top-left is the image's bottom-right
        let p = f.out_to_norm(400, 200).apply(Point::new(0.0, 0.0));
        assert!((p.x - 1.0).abs() < 1e-9 && (p.y - 1.0).abs() < 1e-9, "{p:?}");
    }

    /// Review of #2976: a fully opaque pixel passes through the unflatten unchanged, including a
    /// negative working-space channel (a wide-gamut colour the opaque path keeps) and one above 1.
    #[test]
    fn unflatten_keeps_opaque_pixels_as_they_are() {
        for f in [-0.2f32, -0.0001, 0.0, 0.4, 1.0, 3.5] {
            assert_eq!(unflatten(f, 1.0), f);
        }
    }

    /// Review of #2976: at low alpha the divide can't undershoot below the flattened value's own
    /// negative part, nor overshoot above the larger of it and 1 (a prefilter's ringing, ×1024).
    #[test]
    fn unflatten_bounds_the_colour_at_low_alpha() {
        let a = 1.0 / 512.0;
        // an error of ±0.01 around white, divided by a: ±5 without the bounds
        assert_eq!(unflatten(1.01, a), 1.01);
        assert!((unflatten(0.99, a) - 0.0).abs() < 1e-6);
        assert_eq!(unflatten(-0.05, a), -0.05);
        assert!(unflatten(1.0 - a * 0.5 + 0.02, a) <= 1.02);
        // a colour inside the bounds is the exact inverse of the flatten
        let (c, a) = (0.6f32, 0.5f32);
        assert!((unflatten(c * a + (1.0 - a), a) - c).abs() < 1e-6);
        // almost no alpha keeps the white
        assert_eq!(unflatten(1.0, 0.0), 1.0);
    }
}
