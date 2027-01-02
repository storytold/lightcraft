//! Lens Blur: a shallow depth of field added after the fact.
//!
//! Without a depth map, the scene has two depths: what is in focus (the photo's subject, or the
//! selection of the mask [`LensBlur::focus_mask`](lightcraft_develop::LensBlur) names) and
//! everything else. A pixel's circle of confusion is `R · (1 − focus)`, `R` set by Blur Amount
//! relative to the long edge, so previews and exports match.
//!
//! The blur is gathered from [`LEVELS`] disc blurs of growing radius, blended per pixel by its
//! circle of confusion. Each disc blur runs on a grid coarse enough that the disc spans about
//! [`DISC_CELLS`] cells (its cost doesn't grow with the radius) and is a normalized convolution
//! weighted by how far out of focus each pixel is, so the sharp subject doesn't bleed into the
//! blurred background around it (no halo). Boost brightens highlights before they are spread, so
//! they turn into bright discs (bokeh), as a lens does with scene-linear light.
//!
//! With a depth map stored with the photo ([`LensBlur::depth_map`](lightcraft_develop::LensBlur),
//! estimated by a model in the app) and focusing by depth switched on, the scene has its real
//! depths: what lies within the focal range around the focal distance is in focus, and the blur
//! grows linearly with the depth difference beyond it, in front and behind, as a lens's does (its
//! circle of confusion grows with the disparity difference). The map is coarser than the photo, so
//! it is guided-upsampled by the photo's luminance (its edges land on the photo's), and where the
//! focus mask (or the file's person mattes) selects the subject, the subject takes one focus, its
//! own: its edges (hair) are the mask's. Transition, a stand-in for depth, then does nothing.
//!
//! Bokeh picks the shape the out-of-focus highlights take, as Lightroom's: a disc (Circle), a
//! disc with a bright rim (Bubble), a pentagon (5-Blade), a doughnut (Ring), or a disc that
//! narrows towards the frame's edges into an almond along them (Cat Eye). Every shape is summed
//! from the same per-row spans of the disc, inside its radius, so none costs more than a few
//! spans per row of the disc, and none changes how the focus is kept from bleeding.
//!
//! Brush Refinement paints the focus by hand: Focus brush strokes stay sharp, Blur brush strokes
//! are blurred whatever the focus says.
//!
//! A mask can blur too (Lens Blur among its local adjustments): there the mask's strength is the
//! circle of confusion, so what it fully selects gets the whole blur, its feathered edge less, and
//! what it leaves out stays sharp and doesn't bleed into the blur.
//!
//! Amount is capped at 3.5% of the output's long edge. The disc convolution runs on a grid whose
//! disc radius is at most [`DISC_CELLS`] cells and whose size is capped by [`MAX_CELLS`] per level,
//! so increasing the output resolution or blur radius does not make the convolution kernel grow.
//! The full-resolution passes remain linear in the output pixel count.
//!
//! It runs on the scene-linear image (white-balanced and denoised, before exposure: a blur is
//! linear, so exposure commutes with it). Both renderers share CPU circle-of-confusion preparation.

use lightcraft_develop::{Bokeh, BrushStroke, DevelopSettings, Mask, MaskShape};
use lightcraft_geom::Point;
use lightcraft_raster::{Plane, Rgb32f};

use crate::geometry::Frame;
use crate::masks::{self, Mattes};

/// The largest circle of confusion (Blur Amount 100), as a fraction of the long edge.
pub const MAX_RADIUS: f64 = 0.035;
/// The smallest blur radius that emits a pass, in output pixels.
const MIN_RADIUS: f32 = 0.5;
/// How far from the focus the blur reaches its full size at Transition 100, as a fraction of the
/// long edge (a stand-in for depth: what is near the subject in the picture is usually near it in
/// the scene too, as a lens renders a floor or a wall running away from it).
pub const MAX_TRANSITION: f64 = 0.15;
/// The blur right at the focus's edge, as a share of the full blur (with a transition): the
/// background around a subject is a little soft at once, not cut out sharp.
const EDGE_BLUR: f32 = 0.1;
/// The feather (0..100) of a fixed focus shape's edge ([`lightcraft_develop::FocusShape`]).
const SHAPE_FEATHER: f64 = 40.0;
/// Most cells along the long edge of the grid the distance to the focus is measured on.
const DISTANCE_CELLS: usize = 384;
/// Disc blurs the per-pixel circle of confusion is interpolated between.
pub const LEVELS: usize = 4;
/// Radius, in grid cells, a level's disc blur works at.
const DISC_CELLS: f32 = 8.0;
/// Most cells a level's grid holds (bounds the memory of a full-size export).
const MAX_CELLS: usize = 3_000_000;
/// Weight of in-focus pixels in the blurred levels: enough to keep a level defined where only
/// in-focus pixels are near, too little to bleed them into the background.
pub const FOCUS_WEIGHT: f32 = 1e-4;
/// The brightest highlights grow this much brighter at Boost 100 before they are spread.
pub const BOOST_GAIN: f32 = 4.0;
/// With focusing by depth: the share of the depth range, beyond the focal range, over which the
/// blur grows from none to the full Amount (linearly, as a lens's circle of confusion grows with
/// disparity).
const DEPTH_SPREAD: f32 = 0.35;
/// The guided upsampling of a depth map: its window in map cells (Gaussian sigma), about the band
/// bilinear enlargement leaves uncertain, and its regularization (EV² of log luminance).
const DEPTH_WINDOW: f64 = 1.5;
const DEPTH_EPS: f32 = 0.01;

/// Whether the lens blur of `s` focuses by depth: switched on, with a stored depth map that
/// decodes (a damaged one focuses as without depth).
pub fn by_depth(s: &DevelopSettings) -> bool {
    DepthGrid::of(s).is_some()
}

/// A decoded [`lightcraft_develop::DepthMap`]: 0 farthest .. 1 nearest, over mask coordinates.
struct DepthGrid {
    d: Vec<f32>,
    w: usize,
    h: usize,
}

impl DepthGrid {
    /// The stored map of `s`, when it focuses by depth; `None` without one, or when it is damaged
    /// (the focus is then as without depth).
    fn of(s: &DevelopSettings) -> Option<DepthGrid> {
        let m = s.lens_blur.depth_map.as_ref().filter(|_| s.lens_blur.depth)?;
        let d = m.bytes()?.into_iter().map(|v| f32::from(v) / 255.0).collect();
        Some(DepthGrid { d, w: m.width as usize, h: m.height as usize })
    }

    /// The bilinearly sampled depth at normalized mask point `n` (cell centres at `(i + 0.5) / w`).
    fn at(&self, n: Point) -> f32 {
        let (w, h) = (self.w, self.h);
        let v = |x: usize, y: usize| self.d.get(y.min(h - 1) * w + x.min(w - 1)).copied().unwrap_or(0.0);
        let (fx, fy) = ((n.x * w as f64 - 0.5) as f32, (n.y * h as f64 - 0.5) as f32);
        let (fx, fy) = if fx.is_finite() && fy.is_finite() { (fx.clamp(0.0, (w - 1) as f32), fy.clamp(0.0, (h - 1) as f32)) } else { (0.0, 0.0) };
        let (x0, y0) = (fx as usize, fy as usize);
        let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
        let top = v(x0, y0) + (v(x0 + 1, y0) - v(x0, y0)) * tx;
        let bot = v(x0, y0 + 1) + (v(x0 + 1, y0 + 1) - v(x0, y0 + 1)) * tx;
        top + (bot - top) * ty
    }

    /// The depth at each pixel of a `w × h` output of `frame`, its edges guided onto the photo's
    /// (`log_l`) where the map is coarser than the output.
    fn plane(&self, frame: &Frame, w: usize, h: usize, log_l: &Plane) -> Plane {
        let mut out = Plane::new(w, h);
        // the map is on the photo before lens corrections and Upright, as an AI mask's `seg` is
        let m = frame.for_mask(true).out_to_mask(w, h);
        crate::for_rows(&mut out.data, w, |y, row| {
            for (x, v) in row.iter_mut().enumerate() {
                *v = self.at(m.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5)));
            }
        });
        // output pixels per map cell
        let cell = frame.px_per_long(w) / frame.ow.max(frame.oh).max(1e-9) * (frame.ow / self.w as f64).max(frame.oh / self.h as f64);
        if cell.is_finite() && cell >= 1.0 && log_l.width == w && log_l.height == h {
            out = masks::guided_cross(log_l, &out, (DEPTH_WINDOW * cell) as f32, DEPTH_EPS);
        }
        out
    }
}

/// The stored depth (0 farthest .. 1 nearest) at `p` (normalized mask coordinates: the upright,
/// uncropped photo), for setting the focal distance by clicking the photo; `None` without a depth
/// map (or with a damaged one).
pub fn depth_at(s: &DevelopSettings, p: Point) -> Option<f64> {
    let m = s.lens_blur.depth_map.as_ref()?;
    let d = m.bytes()?.into_iter().map(|v| f32::from(v) / 255.0).collect();
    if !(p.x.is_finite() && p.y.is_finite()) {
        return None;
    }
    let g = DepthGrid { d, w: m.width as usize, h: m.height as usize };
    Some(f64::from(g.at(Point::new(p.x.clamp(0.0, 1.0), p.y.clamp(0.0, 1.0)))))
}

/// What is in focus by depth (see the module docs): 1 within the focal range, falling linearly to
/// 0 over [`DEPTH_SPREAD`] beyond it; the subject (the focus mask's selection, else the file's
/// person mattes) takes one focus, its own.
fn depth_focus(s: &DevelopSettings, frame: &Frame, (img, log_l): (&Rgb32f, &Plane), mattes: Option<&Mattes>, grid: &DepthGrid) -> Option<Plane> {
    let (w, h) = (img.width, img.height);
    let mut depth = grid.plane(frame, w, h, log_l);
    let b = &s.lens_blur;
    let at = |v: f64| if v.is_finite() { (v.clamp(0.0, 100.0) / 100.0) as f32 } else { 0.0 };
    let (plane, half) = (at(b.focal_distance), at(b.focal_range) / 2.0);
    let focus_of = |d: f32| 1.0 - (((d - plane).abs() - half).max(0.0) / DEPTH_SPREAD).clamp(0.0, 1.0);
    let subject = match focus_mask(s) {
        Some(m) => Some(masks::evaluate_one(m, frame, w, h, img, log_l, s.light.exposure as f32, mattes)),
        None if mattes.is_some_and(Mattes::selects_subject) => Some(masks::shape_alpha(&MaskShape::Subject, frame, w, h, img, log_l, 0.0, mattes)),
        None => None,
    };
    // the subject's own depth: where the selection is sure of it
    let own = subject.as_ref().and_then(|m| {
        let (sum, n) = m.data.iter().zip(&depth.data).filter(|(a, _)| **a >= 0.5).fold((0.0f64, 0usize), |(s, n), (_, d)| (s + f64::from(*d), n + 1));
        (n > 0).then(|| focus_of((sum / n as f64) as f32))
    });
    for (i, d) in depth.data.iter_mut().enumerate() {
        let f = focus_of(if d.is_finite() { *d } else { 0.0 });
        *d = match (own, subject.as_ref().and_then(|m| m.data.get(i))) {
            (Some(own), Some(&a)) if a.is_finite() => f + (own - f) * a.clamp(0.0, 1.0),
            _ => f,
        };
    }
    Some(depth)
}

/// Ring (a mirror lens's doughnut) and Bubble (a bright rim): the radius of the dimmer middle, as
/// a share of the bokeh's, and how bright it is, as a share of the rim.
const RING: (f32, f64) = (0.6, 0.15);
const BUBBLE: (f32, f64) = (0.8, 0.5);
/// Cat Eye: how far apart the two discs it is the overlap of sit at the frame's corners, as a
/// share of the radius (half as wide across there; a circle in the middle).
const CAT_EYE: f32 = 1.0;

/// Whether `s` renders a lens blur (switched on, with some amount, and its section's eye open).
pub fn active(s: &DevelopSettings) -> bool {
    let b = &s.lens_blur;
    b.enabled && b.amount.is_finite() && b.amount > 0.0 && s.section_enabled("lensBlur")
}

/// Whether the global blur or a mask within [`masks::max_masks`] needs the blur pass.
pub fn renders(s: &DevelopSettings, limit: usize) -> bool {
    active(s) || blurring_masks(s, limit).next().is_some()
}

/// Whether [`apply`] changes any pixel: [`renders`], with a radius large enough to blur at `px_per_long`.
pub(crate) fn blurs(s: &DevelopSettings, limit: usize, px_per_long: f64) -> bool {
    radius_px(s, px_per_long) >= MIN_RADIUS || mask_passes(s, limit, px_per_long, None).next().is_some()
}

/// The largest circle of confusion (radius in output pixels) at `px_per_long` output pixels per
/// long edge; 0 when [`active`] is false.
pub fn radius_px(s: &DevelopSettings, px_per_long: f64) -> f32 {
    if !active(s) {
        return 0.0;
    }
    let r = s.lens_blur.amount.clamp(0.0, 100.0) / 100.0 * MAX_RADIUS * px_per_long;
    if r.is_finite() { r.max(0.0) as f32 } else { 0.0 }
}

/// The masks that blur what they select, or what they leave out (the Lens Blur block among a
/// mask's local adjustments): shown, with components, the block on and some blur.
fn blurring_masks(s: &DevelopSettings, limit: usize) -> impl Iterator<Item = &Mask> {
    // A mask without blur still consumes a slot in the local adjustment budget.
    masks::evaluated_up_to(&s.masks, limit).filter(|m| !m.adjust.lens_blur_off && m.adjust.lens_blur.is_finite() && m.adjust.lens_blur > 0.0)
}

/// The circle of confusion (radius in output pixels) where mask `m` fully selects.
fn mask_radius_px(m: &Mask, px_per_long: f64) -> f32 {
    let r = m.adjust.lens_blur.clamp(0.0, 100.0) / 100.0 * MAX_RADIUS * px_per_long;
    if r.is_finite() { r.max(0.0) as f32 } else { 0.0 }
}

fn mask_passes(s: &DevelopSettings, limit: usize, px_per_long: f64, stop_before: Option<u32>) -> impl Iterator<Item = (&Mask, f32)> {
    blurring_masks(s, limit)
        .take_while(move |m| stop_before != Some(m.id))
        .map(move |m| (m, mask_radius_px(m, px_per_long)))
        .filter(|&(_, r)| r >= MIN_RADIUS)
}

/// Whether the mask guides Lens Blur. A small preview may skip a pass that a larger render uses.
pub(crate) fn reads_mask(s: &DevelopSettings, limit: usize, id: u32) -> bool {
    (active(s) && focus_mask(s).is_some_and(|m| m.id == id)) || blurring_masks(s, limit).any(|m| m.id == id)
}

/// The distance from the focus (output pixels) at which the blur is full; 0: a sharp cut.
pub fn transition_px(s: &DevelopSettings, px_per_long: f64) -> f32 {
    if !active(s) {
        return 0.0;
    }
    transition_of(s.lens_blur.transition, px_per_long)
}

/// [`transition_px`] for a Transition slider value `t` (0..100).
fn transition_of(t: f64, px_per_long: f64) -> f32 {
    if !t.is_finite() || t <= 0.0 {
        return 0.0;
    }
    let d = t.min(100.0) / 100.0 * MAX_TRANSITION * px_per_long;
    if d.is_finite() { d.max(0.0) as f32 } else { 0.0 }
}

/// A Boost slider value (0..100) as 0..1.
fn boost_of(b: f64) -> f32 {
    if b.is_finite() { (b.clamp(0.0, 100.0) / 100.0) as f32 } else { 0.0 }
}

/// The farthest any lens blur of `s` reads (output pixels): the global one's (its blur, and how far
/// it looks for the focus) or a mask's within [`masks::max_masks`].
pub fn reach_px(s: &DevelopSettings, limit: usize, px_per_long: f64) -> f32 {
    let global = radius_px(s, px_per_long) + transition_px(s, px_per_long);
    blurring_masks(s, limit)
        .map(|m| mask_radius_px(m, px_per_long) + transition_of(m.adjust.lens_blur_transition, px_per_long))
        .fold(global, f32::max)
}

/// `win` (a window of the `full_w × full_h` output) grown by the blur's reach, so a zoomed view
/// blurs its edges with the pixels around them, as the whole render does (the render is cut back
/// to `win`, see [`crate::Plan::keep`]).
pub fn window_for_reads(
    s: &DevelopSettings,
    limit: usize,
    full_w: usize,
    full_h: usize,
    px_per_long: f64,
    win: crate::PixelWindow,
) -> crate::PixelWindow {
    let r = reach_px(s, limit, px_per_long);
    if r <= 0.0 {
        return win;
    }
    let m = (r * 1.25).ceil() as usize + 2;
    let (x0, y0) = (win.x.saturating_sub(m), win.y.saturating_sub(m));
    let x1 = win.x.saturating_add(win.w).saturating_add(m).min(full_w.max(1));
    let y1 = win.y.saturating_add(win.h).saturating_add(m).min(full_h.max(1));
    crate::PixelWindow { x: x0, y: y0, w: x1.saturating_sub(x0).max(1), h: y1.saturating_sub(y0).max(1) }
}

/// What [`apply`] reads from `s`, given [`masks::max_masks`], for render cache keys (empty when no lens blur renders).
pub fn key(s: &DevelopSettings, limit: usize) -> String {
    let mut k = String::new();
    if active(s) {
        k = format!("{:?}", (&s.lens_blur, s.lens_blur.focus_area(s.crop_center())));
    }
    let mut exposure = false;
    for m in focus_mask(s).filter(|_| active(s)).into_iter().chain(blurring_masks(s, limit)) {
        k.push_str(&format!("|{m:?}"));
        exposure |= masks::reads(m).1;
    }
    // An exposure drag keeps the blurred image unless a focus or blur mask reads exposure (#5346).
    if exposure {
        k.push_str(&format!("|{}", s.light.exposure.to_bits()));
    }
    k
}

/// The mask that says what is in focus, if the settings name one that exists and selects something.
/// An AI mask whose selection is still being computed (Find Subject on a slow machine) doesn't
/// count yet: until it is, the subject estimate stays in focus rather than nothing.
fn focus_mask(s: &DevelopSettings) -> Option<&Mask> {
    let id = s.lens_blur.focus_mask?;
    s.masks.iter().find(|m| m.id == id && !m.components.is_empty() && !awaiting_ai(m))
}

/// Whether every component of `m` is an AI selection (Object / Describe) not computed yet.
pub fn awaiting_ai(m: &Mask) -> bool {
    m.components.iter().all(|c| match &c.shape {
        MaskShape::Object { seg, detail, .. } | MaskShape::Prompt { seg, detail, .. } => seg.is_none() && detail.is_empty(),
        _ => false,
    })
}

/// Smoothstep: 0 below `e0`, 1 above `e1`, a smooth S-curve between.
#[inline]
fn smooth(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// What is in focus, 0..1 per pixel of `img` (scene-linear, before exposure, output resolution).
pub fn focus(img: &Rgb32f, s: &DevelopSettings, frame: &Frame, mattes: Option<&Mattes>) -> Plane {
    let (w, h) = (img.width, img.height);
    focus_with((w, h), Some(img), s, frame, mattes, None, DepthGrid::of(s).as_ref()).unwrap_or_else(|| Plane::new(w, h))
}

/// [`focus`], taking the automatic subject estimate from `subject` (made from the whole photo,
/// see [`subject_estimate`]) when there is one, so a window of the output gets the same focus as
/// the whole render; by `depth` when it focuses by depth (which needs the image: `None` without one).
fn focus_with(
    (w, h): (usize, usize),
    img: Option<&Rgb32f>,
    s: &DevelopSettings,
    frame: &Frame,
    mattes: Option<&Mattes>,
    subject: Option<&SubjectEstimate>,
    depth: Option<&DepthGrid>,
) -> Option<Plane> {
    let log_l = img.map(|img| img.map(crate::local::log_lum));
    let guide = img.zip(log_l.as_ref());
    let mut a = match (focus_mask(s), s.lens_blur.focus_area(s.crop_center())) {
        _ if let Some(grid) = depth => depth_focus(s, frame, guide?, mattes, grid)?,
        (Some(m), _) => masks::evaluate_one_with(m, frame, w, h, guide, s.light.exposure as f32, mattes)?,
        // a fixed shape: where it was moved to, else the middle of the crop (in photo
        // coordinates, so it stays put in a zoomed view)
        (None, Some(area)) => {
            let shape = MaskShape::Radial { center: area.center, rx: area.rx, ry: area.ry, angle: 0.0, feather: SHAPE_FEATHER, invert: false };
            masks::shape_alpha_with(&shape, frame, w, h, guide, 0.0, mattes)?
        }
        (None, None) if let Some(est) = subject => est.sample(frame, w, h),
        (None, None) => {
            let mut a = masks::shape_alpha_with(&MaskShape::Subject, frame, w, h, guide, 0.0, mattes)?;
            // the saliency heuristic gives a flat centre about 0.5: in focus too (person mattes
            // are 0 or 1 and stay so)
            a.data.iter_mut().for_each(|v| *v = smooth(0.25, 0.55, *v));
            a
        }
    };
    // Brush Refinement: the Focus brush adds focus, the Blur brush takes it away (last word)
    let b = &s.lens_blur;
    let brush = |strokes: &[BrushStroke]| -> Option<Plane> {
        let mut alpha = Plane::new(w, h);
        masks::rasterize_brush(strokes, frame, guide, &mut alpha)?;
        Some(alpha)
    };
    if !b.focus_strokes.is_empty() {
        let f = brush(&b.focus_strokes)?;
        a.data.iter_mut().zip(&f.data).for_each(|(v, f)| *v = v.max(*f));
    }
    if !b.blur_strokes.is_empty() {
        let bl = brush(&b.blur_strokes)?;
        a.data.iter_mut().zip(&bl.data).for_each(|(v, b)| *v *= 1.0 - b.clamp(0.0, 1.0));
    }
    a.data.iter_mut().for_each(|v| *v = if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 });
    Some(a)
}

/// Long edge of the small render [`subject_point`] looks at.
const SUBJECT_EDGE: usize = 256;

/// Long edge of the small render [`subject_estimate`] makes of the whole photo.
const ESTIMATE_EDGE: usize = 384;

/// The automatic subject estimate (the saliency heuristic, for a photo without a person matte)
/// made once from the whole, uncropped photo at [`ESTIMATE_EDGE`]: every render of the photo,
/// whole or a window of it, samples the same estimate, so a zoomed view keeps the focus the
/// whole render has (the heuristic reads its neighbourhood, which a window cuts off).
#[derive(Debug)]
pub struct SubjectEstimate {
    plane: Plane,
    frame: Frame,
}

impl SubjectEstimate {
    /// The estimate at each pixel of a `w × h` output of `frame` (bilinear).
    fn sample(&self, frame: &Frame, w: usize, h: usize) -> Plane {
        let (pw, ph) = (self.plane.width, self.plane.height);
        let mut out = Plane::new(w, h);
        if pw == 0 || ph == 0 || self.plane.data.len() != pw * ph {
            return out;
        }
        let to_norm = frame.out_to_norm(w, h);
        let to_proxy = self.frame.norm_to_out(pw, ph);
        let at = |x: usize, y: usize| self.plane.data.get(y.min(ph - 1) * pw + x.min(pw - 1)).copied().unwrap_or(0.0);
        for (i, v) in out.data.iter_mut().enumerate() {
            let n = to_norm.apply(lightcraft_geom::Point::new((i % w) as f64 + 0.5, (i / w) as f64 + 0.5));
            let p = to_proxy.apply(n);
            let (fx, fy) = ((p.x - 0.5).clamp(0.0, (pw - 1) as f64), (p.y - 0.5).clamp(0.0, (ph - 1) as f64));
            if !(fx.is_finite() && fy.is_finite()) {
                continue;
            }
            let (x0, y0) = (fx as usize, fy as usize);
            let (tx, ty) = ((fx - x0 as f64) as f32, (fy - y0 as f64) as f32);
            let top = at(x0, y0) + (at(x0 + 1, y0) - at(x0, y0)) * tx;
            let bot = at(x0, y0 + 1) + (at(x0 + 1, y0 + 1) - at(x0, y0 + 1)) * tx;
            *v = top + (bot - top) * ty;
        }
        out
    }
}

/// The [`SubjectEstimate`] the lens blur of `s` focuses on, when it focuses on the automatic
/// subject estimate (switched on, no focus mask, no fixed shape) of a photo without a person
/// matte; `None` otherwise (the focus then needs no whole-photo data).
pub fn subject_estimate(src: &Rgb32f, s: &DevelopSettings, mattes: Option<&Mattes>) -> Option<SubjectEstimate> {
    if !active(s)
        || by_depth(s)
        || focus_mask(s).is_some()
        || s.lens_blur.focus_area(s.crop_center()).is_some()
        || mattes.is_some_and(Mattes::selects_subject)
    {
        return None;
    }
    if src.width == 0 || src.height == 0 || src.data.len() != src.width.saturating_mul(src.height) {
        return None;
    }
    let frame = Frame::new(src.width, src.height, s, false);
    let (w, h) = frame.fit(ESTIMATE_EDGE, ESTIMATE_EDGE);
    #[cfg(test)]
    tests::ESTIMATES.with(|n| n.set(n.get() + 1));
    if w == 0 || h == 0 {
        return None;
    }
    let mut img = frame.sample(src, w, h);
    // the subject of a negative is the positive's
    crate::negative::apply_in(&mut img, s, Some(&frame));
    let log_l = img.map(crate::local::log_lum);
    let mut plane = masks::shape_alpha(&MaskShape::Subject, &frame, w, h, &img, &log_l, 0.0, None);
    // the saliency heuristic gives a flat centre about 0.5: in focus too
    plane.data.iter_mut().for_each(|v| *v = smooth(0.25, 0.55, *v));
    Some(SubjectEstimate { plane, frame })
}

/// Where the photo's subject most likely is, for a photo whose camera recorded no focus point: the
/// peak of the subject estimate (person mattes, else the saliency heuristic) over the whole,
/// uncropped photo, in normalized mask coordinates. `None` for an empty source.
pub fn subject_point(src: &Rgb32f, s: &DevelopSettings, mattes: Option<&Mattes>) -> Option<lightcraft_geom::Point> {
    if src.width == 0 || src.height == 0 || src.data.len() != src.width.saturating_mul(src.height) {
        return None;
    }
    let frame = Frame::new(src.width, src.height, s, false);
    let (w, h) = frame.fit(SUBJECT_EDGE, SUBJECT_EDGE);
    if w == 0 || h == 0 {
        return None;
    }
    let mut img = frame.sample(src, w, h);
    // the subject of a negative is the positive's
    crate::negative::apply_in(&mut img, s, Some(&frame));
    let log_l = img.map(crate::local::log_lum);
    let a = masks::shape_alpha(&MaskShape::Subject, &frame, w, h, &img, &log_l, 0.0, mattes);
    let (i, _) = a.data.iter().enumerate().filter(|(_, v)| v.is_finite()).max_by(|x, y| x.1.total_cmp(y.1))?;
    let n = frame.out_to_norm(w, h).apply(lightcraft_geom::Point::new((i % w) as f64 + 0.5, (i / w) as f64 + 0.5));
    (n.x.is_finite() && n.y.is_finite()).then(|| lightcraft_geom::Point::new(n.x.clamp(0.0, 1.0), n.y.clamp(0.0, 1.0)))
}

/// [`subject_point`] on the photo before lens corrections and Upright, where the stored depth map
/// is (see [`depth_at`]).
pub fn subject_photo_point(src: &Rgb32f, s: &DevelopSettings, mattes: Option<&Mattes>) -> Option<Point> {
    let p = subject_point(src, s, mattes)?;
    Some(Frame::new(src.width, src.height, s, false).for_mask(true).norm_to_mask(p))
}

/// Blur what is out of focus in `img` (scene-linear, before exposure, at output resolution;
/// `frame` and `px_per_long` describe that output), then what each mask with a Lens Blur
/// adjustment selects (in mask order). Does nothing when no lens blur renders.
pub fn apply(img: &mut Rgb32f, s: &DevelopSettings, frame: &Frame, px_per_long: f64, mattes: Option<&Mattes>) {
    apply_with(img, s, frame, px_per_long, mattes, None);
}

/// [`apply`] with the photo's [`SubjectEstimate`] (renders pass [`subject_estimate`]'s).
pub fn apply_with(
    img: &mut Rgb32f,
    s: &DevelopSettings,
    frame: &Frame,
    px_per_long: f64,
    mattes: Option<&Mattes>,
    subject: Option<&SubjectEstimate>,
) {
    let limit = masks::max_masks(frame, img.width, img.height);
    BlurPasses { s, frame, px_per_long, mattes, subject, limit }.apply(img, None);
}

/// Run the plan's blur passes, keeping the full render's mask budget when making a reduced
/// stand-in. For a colour picker, stop before the pass that first reads its mask.
pub(crate) fn apply_up_to(img: &mut Rgb32f, plan: &crate::Plan<'_>, subject: Option<&SubjectEstimate>, limit: usize, stop_before: Option<u32>) {
    BlurPasses { s: &plan.settings, frame: &plan.frame, px_per_long: plan.px_per_long, mattes: plan.mattes.as_deref(), subject, limit }
        .apply(img, stop_before);
}

/// Whether the plan can emit multiple blur passes. An in-place GPU caller needs the original
/// image for CPU fallback if a later pass fails after an earlier one changes the image.
pub fn multiple_passes(plan: &crate::Plan<'_>) -> bool {
    if plan.w.checked_mul(plan.h).is_none_or(|pixels| pixels == 0) {
        return false;
    }
    let s = &plan.settings;
    let limit = masks::max_masks(&plan.frame, plan.w, plan.h);
    let mut local = mask_passes(s, limit, plan.px_per_long, None);
    local.next().is_some() && (radius_px(s, plan.px_per_long) >= MIN_RADIUS || local.next().is_some())
}

/// Whether preparing any pass of the plan needs the rendered image: the global focus (a mask, a
/// subject without an estimate or matte, an Auto Mask brush) or a blurring mask (a range, sky or
/// saliency shape without a matte, an Auto Mask stroke, Refine Edges, a coarse segmentation).
/// A caller that blurs in place checks this before the first pass, so it never runs passes that a
/// later one forces it to discard ([`for_each_blur`] would return `false`).
/// `subject` is the photo's [`subject_estimate`].
pub fn needs_image(plan: &crate::Plan<'_>, subject: Option<&SubjectEstimate>) -> bool {
    let (s, frame, mattes) = (&*plan.settings, &plan.frame, plan.mattes.as_deref());
    let w = plan.w;
    if radius_px(s, plan.px_per_long) >= MIN_RADIUS {
        let b = &s.lens_blur;
        // focusing by depth guides the stored map onto the photo's edges: it needs the image
        let focus = by_depth(s)
            || match (focus_mask(s), b.focus_area(s.crop_center())) {
                (Some(m), _) => masks::mask_needs_image(m, frame, w, mattes),
                (None, Some(_)) => false,
                (None, None) => subject.is_none() && masks::shape_needs_image(&MaskShape::Subject, frame, w, mattes),
            };
        if focus || b.focus_strokes.iter().chain(&b.blur_strokes).any(|stroke| stroke.auto_mask) {
            return true;
        }
    }
    mask_passes(s, masks::max_masks(frame, w, plan.h), plan.px_per_long, None).any(|(m, _)| masks::mask_needs_image(m, frame, w, mattes))
}

/// Stream the global blur, then the ordered mask blurs, without reading the rendered image.
///
/// Each pass receives a row-major plane of normalized circles of confusion, the maximum radius
/// in output pixels, the normalized highlight boost, and the output window's pixel origin.
/// A radius below half a pixel emits no pass. Returns `false` if preparation needs the rendered
/// image or the callback fails, or if the global blur has a bokeh shape other than a circle (the
/// device blurs circles only: the caller replays [`apply_with`] on the CPU, before any pass has
/// run). Some passes may already have run, so the caller must discard their results and replay
/// [`apply_with`] from the original image.
/// `subject` is the photo's [`subject_estimate`].
pub fn for_each_blur(
    plan: &crate::Plan<'_>,
    subject: Option<&SubjectEstimate>,
    mut pass: impl FnMut(&[f32], f32, f32, (usize, usize)) -> bool,
) -> bool {
    let limit = masks::max_masks(&plan.frame, plan.w, plan.h);
    let passes = BlurPasses { s: &plan.settings, frame: &plan.frame, px_per_long: plan.px_per_long, mattes: plan.mattes.as_deref(), subject, limit };
    if plan.settings.lens_blur.bokeh != Bokeh::Circle && radius_px(&plan.settings, plan.px_per_long) >= MIN_RADIUS {
        return false;
    }
    passes.run(plan.w, plan.h, None, None, |_, coc, r, boost, origin, _| pass(coc, r, boost, origin))
}

struct BlurPasses<'a> {
    s: &'a DevelopSettings,
    frame: &'a Frame,
    px_per_long: f64,
    mattes: Option<&'a Mattes>,
    subject: Option<&'a SubjectEstimate>,
    limit: usize,
}

impl BlurPasses<'_> {
    fn apply(&self, img: &mut Rgb32f, stop_before: Option<u32>) {
        let (w, h) = (img.width, img.height);
        if w == 0 || h == 0 || img.data.len() != w.saturating_mul(h) {
            return;
        }
        self.run(w, h, Some(img), stop_before, |img, coc, r, boost, origin, aperture| {
            let Some(img) = img else { return false };
            blur(img, coc, r, boost, origin, aperture);
            true
        });
    }

    fn run(
        &self,
        w: usize,
        h: usize,
        mut img: Option<&mut Rgb32f>,
        stop_before: Option<u32>,
        mut pass: impl FnMut(Option<&mut Rgb32f>, &[f32], f32, f32, (usize, usize), Aperture) -> bool,
    ) -> bool {
        let Self { s, frame, px_per_long, mattes, subject, limit } = *self;
        let Some(pixels) = w.checked_mul(h) else { return false };
        if pixels == 0 {
            return true;
        }
        // A zoomed view's coarse grids line up with the whole render's.
        let at = |v: f64| if v.is_finite() && v > 0.0 { v.round() as usize } else { 0 };
        let origin = frame.view.map_or((0, 0), |v| (at(v.x), at(v.y)));
        let full = frame.view.map_or((w as f32, h as f32), |v| (v.full_w as f32, v.full_h as f32));
        if let Some(id) = stop_before
            && active(s)
            && focus_mask(s).is_some_and(|m| m.id == id)
        {
            return true;
        }
        let r = radius_px(s, px_per_long);
        if r >= MIN_RADIUS {
            let depth = DepthGrid::of(s);
            let Some(mut focus) = crate::timed("lens blur focus", || focus_with((w, h), img.as_deref(), s, frame, mattes, subject, depth.as_ref()))
            else {
                return false;
            };
            // The blur grows with the distance from what is in focus, as with depth; with real depth, it already does.
            let distance = if depth.is_some() { 0.0 } else { transition_px(s, px_per_long) };
            let ramp = crate::timed("lens blur transition", || transition_ramp(&focus, distance, px_per_long, origin));
            apply_ramp(&mut focus, ramp.as_ref(), |f| 1.0 - f);
            if !pass(img.as_deref_mut(), &focus.data, r, boost_of(s.lens_blur.boost), origin, Aperture { bokeh: s.lens_blur.bokeh, full }) {
                return false;
            }
        }
        let ev = s.light.exposure as f32;
        for (m, r) in mask_passes(s, limit, px_per_long, stop_before) {
            let coc = {
                let input = img.as_deref();
                let log_l = input.map(|img| img.map(crate::local::log_lum));
                crate::timed("lens blur mask", || masks::evaluate_one_with(m, frame, w, h, input.zip(log_l.as_ref()), ev, mattes))
            };
            let Some(mut coc) = coc else {
                return false;
            };
            // The mask's strength, including Amount, controls the blur. Outside the mask the
            // blur is proportional to how far the strength is below Amount.
            let a = &m.adjust;
            let top = if a.amount.is_finite() { (a.amount / 100.0).clamp(0.0, 1.0) as f32 } else { 0.0 };
            coc.map_in_place(|c| {
                let v = if c.is_finite() { c.clamp(0.0, 1.0) } else { 0.0 };
                if a.lens_blur_outside { (top - v).max(0.0) } else { v }
            });
            let distance = transition_of(a.lens_blur_transition, px_per_long);
            if distance > 0.5 {
                let sharp = coc.map(|c| 1.0 - c);
                if let Some(ramp) = transition_ramp(&sharp, distance, px_per_long, origin) {
                    apply_ramp(&mut coc, Some(&ramp), |c| c);
                }
            }
            if !pass(img.as_deref_mut(), &coc.data, r, boost_of(a.lens_blur_boost), origin, Aperture { bokeh: Bokeh::Circle, full }) {
                return false;
            }
        }
        true
    }
}

/// Convert focus or mask coverage to blur strength and apply the distance falloff in one pass.
fn apply_ramp(plane: &mut Plane, ramp: Option<&Ramp>, strength: impl Fn(f32) -> f32 + Sync + Send) {
    crate::for_rows(&mut plane.data, plane.width, |y, row| {
        for (x, value) in row.iter_mut().enumerate() {
            let c = strength(*value);
            *value = if c == 0.0 { 0.0 } else { c * ramp.map_or(1.0, |r| r.at(x, y)) };
        }
    });
}

/// How much of the full blur each pixel gets for its distance from the focus: [`EDGE_BLUR`] at
/// the focus's edge, growing smoothly to all of it `d` pixels away.
struct Ramp {
    /// Distance from the focus, in grid cells.
    dist: Plane,
    /// Pixels per cell.
    g: usize,
    d: f32,
    /// Where pixel (0, 0) sits in the grid (the grid follows the whole output's cells).
    shift: (usize, usize),
}

impl Ramp {
    /// The share of the full blur pixel `(x, y)` in the window gets.
    fn at(&self, x: usize, y: usize) -> f32 {
        let (x, y) = (x + self.shift.0, y + self.shift.1);
        let g = self.g as f32;
        // bilinear in the grid, cell centres at +0.5
        let (fx, fy) = (((x as f32 + 0.5) / g - 0.5).max(0.0), ((y as f32 + 0.5) / g - 0.5).max(0.0));
        let (gw, gh) = (self.dist.width, self.dist.height);
        let (x0, y0) = ((fx as usize).min(gw - 1), (fy as usize).min(gh - 1));
        let (x1, y1) = ((x0 + 1).min(gw - 1), (y0 + 1).min(gh - 1));
        let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
        let v = |x: usize, y: usize| self.dist.data.get(y * gw + x).copied().unwrap_or(f32::MAX);
        let top = v(x0, y0) + (v(x1, y0) - v(x0, y0)) * tx;
        let bot = v(x0, y1) + (v(x1, y1) - v(x0, y1)) * tx;
        let px = (top + (bot - top) * ty) * g;
        EDGE_BLUR + (1.0 - EDGE_BLUR) * smooth(0.0, self.d, px)
    }
}

/// The [`Ramp`] for `focus` over `d` pixels; `None` for a sharp cut (`d` 0) or nothing in focus.
/// Distances are chamfer distances (steps of 1 and √2 cells) on a grid of about
/// [`DISTANCE_CELLS`] along the photo's long edge (`px_per_long`: the cell size follows the
/// photo's scale, not the rendered window's, and its cells are the whole output's: `origin` is
/// where a window's pixel (0, 0) sits in it, so a zoomed view measures as the whole render does):
/// what is in focus are the cells mostly in focus.
fn transition_ramp(focus: &Plane, d: f32, px_per_long: f64, origin: (usize, usize)) -> Option<Ramp> {
    let (w, h) = (focus.width, focus.height);
    // (a NaN distance is no transition)
    if d.is_nan() || d <= 0.5 || w == 0 || h == 0 || focus.data.len() != w * h {
        return None;
    }
    let per_cell = px_per_long / DISTANCE_CELLS as f64;
    let g = if per_cell.is_finite() { (per_cell.ceil() as usize).clamp(1, w.max(h)) } else { 1 };
    let shift = (origin.0 % g, origin.1 % g);
    // the grid covers the window shifted into the whole output's cells
    let (gw, gh) = ((w + shift.0).div_ceil(g), (h + shift.1).div_ceil(g));
    let mut dist = Plane::new(gw, gh);
    // Each grid cell averages a disjoint patch. Keep the row-major accumulation
    // order within each cell so threshold decisions agree across thread counts.
    crate::for_rows(&mut dist.data, gw, |cy, row| {
        let y0 = (cy * g).saturating_sub(shift.1);
        let y1 = ((cy + 1) * g - shift.1).min(h);
        for (cx, cell) in row.iter_mut().enumerate() {
            let x0 = (cx * g).saturating_sub(shift.0);
            let x1 = ((cx + 1) * g - shift.0).min(w);
            let mut sum = 0.0f32;
            for y in y0..y1 {
                if let Some(values) = focus.data.get(y * w + x0..y * w + x1) {
                    for value in values {
                        sum += value;
                    }
                }
            }
            let count = (x1 - x0) * (y1 - y0);
            *cell = if sum / count as f32 > 0.5 { 0.0 } else { f32::MAX };
        }
    });
    if !dist.data.contains(&0.0) {
        return None;
    }
    let diag = std::f32::consts::SQRT_2;
    let at = |d: &Plane, x: isize, y: isize| {
        if x < 0 || y < 0 || x >= gw as isize || y >= gh as isize {
            f32::MAX
        } else {
            d.data.get(y as usize * gw + x as usize).copied().unwrap_or(f32::MAX)
        }
    };
    // forward then backward chamfer passes
    for y in 0..gh as isize {
        for x in 0..gw as isize {
            let c = at(&dist, x, y)
                .min(at(&dist, x - 1, y) + 1.0)
                .min(at(&dist, x, y - 1) + 1.0)
                .min(at(&dist, x - 1, y - 1) + diag)
                .min(at(&dist, x + 1, y - 1) + diag);
            if let Some(v) = dist.data.get_mut(y as usize * gw + x as usize) {
                *v = c;
            }
        }
    }
    for y in (0..gh as isize).rev() {
        for x in (0..gw as isize).rev() {
            let c = at(&dist, x, y)
                .min(at(&dist, x + 1, y) + 1.0)
                .min(at(&dist, x, y + 1) + 1.0)
                .min(at(&dist, x + 1, y + 1) + diag)
                .min(at(&dist, x - 1, y + 1) + diag);
            if let Some(v) = dist.data.get_mut(y as usize * gw + x as usize) {
                *v = c;
            }
        }
    }
    Some(Ramp { dist, g, d, shift })
}

/// Blur `img` by a circle of confusion `coc · r` pixels per pixel (`coc` 0..1, one per pixel),
/// highlights brightened by `boost` (0..1) before they are spread into `aperture`'s shape.
/// `origin`: where `img`'s pixel (0, 0) sits in the whole output (a zoomed view's window), so the
/// coarse grids line up with the whole render's.
fn blur(img: &mut Rgb32f, coc: &[f32], r: f32, boost: f32, origin: (usize, usize), aperture: Aperture) {
    let w = img.width;
    // highlights brightened before they are spread (the bokeh), the rest as it is
    let gain = |c: [f32; 3]| 1.0 + BOOST_GAIN * boost * smooth(0.5, 1.0, lightcraft_color::luminance_2020(c));
    let levels = levels(img, coc, r, &gain, origin, aperture);
    // each pixel between the two levels around its circle of confusion (level 0: the image)
    crate::for_rows(&mut img.data, w, |y, row| {
        for (x, px) in row.iter_mut().enumerate() {
            let i = y * w + x;
            let t = coc.get(i).copied().unwrap_or(0.0) * LEVELS as f32;
            let k = (t.floor().max(0.0) as usize).min(LEVELS - 1);
            let fr = (t - k as f32).clamp(0.0, 1.0);
            let cur = *px;
            let at = |k: usize| match k {
                0 => cur,
                k => levels.get(k - 1).map_or(cur, |l| l.sample(x, y)),
            };
            let (a, b) = (at(k), at(k + 1));
            *px = std::array::from_fn(|c| a[c] + (b[c] - a[c]) * fr);
        }
    });
}

/// One disc blur, on a grid `f` times coarser than the image.
struct Level {
    img: Rgb32f,
    f: usize,
    /// Where image pixel (0, 0) sits on the grid's pixels (the whole output's cells).
    shift: (usize, usize),
}

impl Level {
    /// The blurred value at image pixel `(x, y)`.
    fn sample(&self, x: usize, y: usize) -> [f32; 3] {
        let f = self.f as f32;
        self.img.sample_bilinear(((x + self.shift.0) as f32 + 0.5) / f, ((y + self.shift.1) as f32 + 0.5) / f)
    }
}

/// Rows of the image per band of the one-pass level fill (at least; a band is never shorter than
/// the coarsest level's cells).
const BAND_ROWS: usize = 64;

/// One level's grid: radius `radius` pixels, cells `f` pixels wide, `lw × lh` of them, taking the
/// pixels whose circle of confusion lies in `lo..hi`.
struct Grid {
    radius: f32,
    f: usize,
    shift: (usize, usize),
    lw: usize,
    lh: usize,
    lo: f32,
    hi: f32,
}

/// What a band of image rows adds to one level: the cell rows from `cy_lo` on it touches.
#[derive(Default)]
struct BandCells {
    cy_lo: usize,
    cells: Vec<[f32; 4]>,
}

/// The [`LEVELS`] levels (level `k`, from 1: radius `k / LEVELS · r` pixels, the disc blur of the
/// pixels at least that far out of focus), filled in one pass over `img`: each pixel is read and
/// its `gain` computed once, then added to every level's cells.
fn levels(img: &Rgb32f, coc: &[f32], r: f32, gain: &(impl Fn([f32; 3]) -> f32 + Sync), origin: (usize, usize), aperture: Aperture) -> Vec<Level> {
    crate::timed("lens blur levels", || levels_banded(img, coc, r, gain, origin, aperture, BAND_ROWS))
}

/// [`levels`] with bands of at least `min_band` rows. Bands are fixed by the rows (aligned to the
/// whole output's), not by the threads, so the sums come out the same on any machine.
fn levels_banded(
    img: &Rgb32f,
    coc: &[f32],
    r: f32,
    gain: &(impl Fn([f32; 3]) -> f32 + Sync),
    origin: (usize, usize),
    aperture: Aperture,
    min_band: usize,
) -> Vec<Level> {
    let (w, h) = (img.width, img.height);
    let grids: Vec<Grid> = (1..=LEVELS)
        .map(|k| {
            let radius = r * k as f32 / LEVELS as f32;
            let (f, shift, lw, lh) = level_grid(w, h, radius, origin);
            Grid { radius, f, shift, lw, lh, lo: (k - 1) as f32 / LEVELS as f32, hi: k as f32 / LEVELS as f32 }
        })
        .collect();
    let band = grids.iter().map(|g| g.f).max().unwrap_or(1).max(min_band).max(1);
    // where the first band's boundary falls above row 0 (the bands follow the whole output's rows)
    let above = origin.1 % band;
    let count = if h == 0 { 0 } else { (h - 1 + above) / band + 1 };
    let mut bands: Vec<Vec<BandCells>> = (0..count).map(|_| Vec::new()).collect();
    crate::for_rows(&mut bands, 1, |bi, slot| {
        let Some(slot) = slot.first_mut() else { return };
        let y0 = (bi * band).saturating_sub(above);
        let y1 = ((bi + 1) * band).saturating_sub(above).min(h);
        *slot = grids
            .iter()
            .map(|g| {
                let cy_lo = (y0 + g.shift.1) / g.f;
                let cy_hi = (y1.saturating_sub(1) + g.shift.1) / g.f;
                BandCells { cy_lo, cells: vec![[0f32; 4]; g.lw.saturating_mul(cy_hi.saturating_sub(cy_lo) + 1)] }
            })
            .collect();
        // each pixel's gain, once for all the levels (NaN: left out, a non-finite pixel would
        // spread over the whole disc)
        let mut gains = vec![f32::NAN; w];
        for y in y0..y1 {
            let Some(pixels) = img.data.get(y * w..(y + 1) * w) else { continue };
            let cocs = coc.get(y * w..).unwrap_or(&[]);
            for (g0, c) in gains.iter_mut().zip(pixels) {
                *g0 = if c.iter().all(|v| v.is_finite()) { gain(*c) } else { f32::NAN };
            }
            for (g, bc) in grids.iter().zip(slot.iter_mut()) {
                let Some(base) = ((y + g.shift.1) / g.f).checked_sub(bc.cy_lo).map(|r| r * g.lw) else { continue };
                let Some(row) = bc.cells.get_mut(base..base + g.lw) else { continue };
                let (mut cx, mut rem) = (g.shift.0 / g.f, g.shift.0 % g.f);
                for ((c, d), g0) in pixels.iter().zip(cocs).zip(&gains) {
                    if !g0.is_nan()
                        && let Some(cell) = row.get_mut(cx)
                    {
                        let wt = FOCUS_WEIGHT + smooth(g.lo, g.hi, *d);
                        let gw = g0 * wt;
                        *cell = [cell[0] + c[0] * gw, cell[1] + c[1] * gw, cell[2] + c[2] * gw, cell[3] + wt];
                    }
                    rem += 1;
                    if rem == g.f {
                        rem = 0;
                        cx += 1;
                    }
                }
            }
        }
    });
    // each level's band partials, in band order, moved out so a level's are freed once it is summed
    let mut parts: Vec<Vec<BandCells>> = (0..grids.len()).map(|_| Vec::with_capacity(bands.len())).collect();
    for band in bands {
        for (level, bc) in parts.iter_mut().zip(band) {
            level.push(bc);
        }
    }
    grids
        .iter()
        .zip(parts)
        .map(|(g, parts)| {
            let mut cells = vec![[0f32; 4]; g.lw * g.lh];
            // one past the last cell row a band's partial holds
            let end = |bc: &BandCells| bc.cy_lo + bc.cells.len().checked_div(g.lw).unwrap_or(0);
            // a cell row is the sum of what the bands (in order) added to it; the bands' cell rows
            // only grow, so the ones that reach row `cy` (one or two) are found by bisection
            crate::for_rows(&mut cells, g.lw, |cy, row| {
                let first = parts.partition_point(|bc| end(bc) <= cy);
                for bc in parts.get(first..).unwrap_or(&[]).iter().take_while(|bc| bc.cy_lo <= cy) {
                    let Some(part) = cy.checked_sub(bc.cy_lo).and_then(|r| bc.cells.get(r * g.lw..(r + 1) * g.lw)) else { continue };
                    for (cell, p) in row.iter_mut().zip(part) {
                        *cell = std::array::from_fn(|c| cell[c] + p[c]);
                    }
                }
            });
            drop(parts);
            let place = aperture.place(g.f, g.shift, origin);
            Level { img: disc(&cells, g.lw, g.lh, g.radius / g.f as f32, &place), f: g.f, shift: g.shift }
        })
        .collect()
}

/// Grid scale (pixels per cell), window shift within the grid, and grid width and height for
/// one disc level.
pub fn level_grid(w: usize, h: usize, radius: f32, origin: (usize, usize)) -> (usize, (usize, usize), usize, usize) {
    let at_least = ((w as f64 * h as f64) / MAX_CELLS as f64).sqrt().ceil() as usize;
    let max_edge = w.max(h).max(1);
    let mut f = ((radius / DISC_CELLS).ceil() as usize).max(at_least).clamp(1, max_edge);
    loop {
        let shift = (origin.0 % f, origin.1 % f);
        let (lw, lh) = (w.saturating_add(shift.0).div_ceil(f), h.saturating_add(shift.1).div_ceil(f));
        if lw.saturating_mul(lh) <= MAX_CELLS || f == max_edge {
            return (f, shift, lw, lh);
        }
        f = f.saturating_add(1);
    }
}

/// The bokeh's shape, and the size of the whole output (pixels) a window of it sits in (Cat Eye
/// changes across the frame).
#[derive(Clone, Copy)]
struct Aperture {
    bokeh: Bokeh,
    full: (f32, f32),
}

impl Aperture {
    /// Where the cells of a level's grid (`f` pixels wide, image pixel (0, 0) at `shift` on it, the
    /// image at `origin` in the whole output) sit in the frame.
    fn place(&self, f: usize, shift: (usize, usize), origin: (usize, usize)) -> Place {
        let half_diagonal = (self.full.0.hypot(self.full.1) / 2.0).max(1.0);
        let first = |o: usize, s: usize, full: f32| (o as f32 - s as f32 + f as f32 / 2.0 - full / 2.0) / half_diagonal;
        Place {
            bokeh: self.bokeh,
            x0: first(origin.0, shift.0, self.full.0),
            y0: first(origin.1, shift.1, self.full.1),
            step: f as f32 / half_diagonal,
        }
    }
}

/// A level's bokeh, and where its cells sit: cell `(x, y)`'s centre is at `(x0 + x · step, y0 +
/// y · step)` from the frame's centre, in units of half its diagonal.
struct Place {
    bokeh: Bokeh,
    x0: f32,
    y0: f32,
    step: f32,
}

/// One row of a bokeh kernel, `dy` rows from the cell it is read around: the cells `lo..=hi` along
/// the row at weight `wt`, and the two partly covered cells beside them (offset, weight).
struct Span {
    dy: isize,
    lo: isize,
    hi: isize,
    wt: f64,
    ends: [(isize, f64); 2],
}

impl Span {
    /// Row `dy` taking the cells whose centres lie in `xl..xr` (cell centres at whole numbers),
    /// and the cells beside them by how far the span reaches past their neighbours' centres, at
    /// weight `wt`: the disc's rule.
    fn new(dy: isize, xl: f32, xr: f32, wt: f64) -> Option<Span> {
        if xl.is_nan() || xr.is_nan() || xl > xr {
            return None;
        }
        let (lo, hi) = (xl.ceil(), xr.floor());
        Some(Span {
            dy,
            lo: lo as isize,
            hi: hi as isize,
            wt,
            ends: [(lo as isize - 1, wt * (lo - xl) as f64), (hi as isize + 1, wt * (xr - hi) as f64)],
        })
    }

    /// Row `dy` taking each cell by how much of it `xl..xr` covers, at weight `wt` (the shaped
    /// bokehs: a row that only grazes the shape weighs little, so its tips stay thin).
    fn covering(dy: isize, xl: f32, xr: f32, wt: f64) -> Option<Span> {
        if xl.is_nan() || xr.is_nan() || xl > xr {
            return None;
        }
        if xr - xl >= 1.0 {
            return Span::new(dy, xl + 0.5, xr - 0.5, wt);
        }
        // narrower than a cell: shared by the one or two cells it touches
        let (k0, k1) = ((xl + 0.5).floor(), (xr + 0.5).floor());
        let split = if k0 == k1 { xr } else { k0 + 0.5 };
        Some(Span { dy, lo: 1, hi: 0, wt, ends: [(k0 as isize, wt * (split - xl) as f64), (k1 as isize, wt * (xr - split) as f64)] })
    }
}

/// Into `spans`, the kernel of `bokeh` with radius `rho` cells, for a cell at `at` in the frame
/// (see [`Place`]). The kernel is read around a cell, so it is the shape a point of light spreads
/// into turned half a turn (the same for all but 5-Blade).
fn kernel(bokeh: Bokeh, rho: f32, at: (f32, f32), spans: &mut Vec<Span>) {
    spans.clear();
    let n = rho.ceil() as isize;
    // Cat Eye: the overlap of two discs, apart along the line from the frame's centre
    let (ox, oy) = {
        let d = at.0.hypot(at.1);
        let s = if d.is_finite() && d > 1.0 {
            1.0 / d
        } else if d.is_finite() {
            1.0
        } else {
            0.0
        };
        (CAT_EYE * rho / 2.0 * at.0 * s, CAT_EYE * rho / 2.0 * at.1 * s)
    };
    for dy in -n..=n {
        let centred = |r: f32| {
            let q = r * r - (dy * dy) as f32;
            (q >= 0.0).then(|| q.sqrt())
        };
        let disc_row = |r: f32, wt: f64| centred(r).and_then(|hw| Span::covering(dy, -hw, hw, wt));
        match bokeh {
            Bokeh::Circle => spans.extend(centred(rho).and_then(|hw| Span::new(dy, -hw, hw, 1.0))),
            Bokeh::Bubble | Bokeh::Ring => {
                let (inner, fill) = if bokeh == Bokeh::Ring { RING } else { BUBBLE };
                spans.extend(disc_row(rho, 1.0));
                spans.extend(disc_row(rho * inner, fill - 1.0));
            }
            Bokeh::Blades5 => spans.extend(pentagon(rho, dy as f32).and_then(|(l, r)| Span::covering(dy, l, r, 1.0))),
            Bokeh::CatEye => {
                let row = |cx: f32, cy: f32| {
                    let q = rho * rho - (dy as f32 - cy) * (dy as f32 - cy);
                    (q >= 0.0).then(|| (cx - q.sqrt(), cx + q.sqrt()))
                };
                if let (Some(a), Some(b)) = (row(ox, oy), row(-ox, -oy)) {
                    spans.extend(Span::covering(dy, a.0.max(b.0), a.1.min(b.1), 1.0));
                }
            }
        }
    }
}

/// Where row `dy` crosses a regular pentagon of circumradius `rho` with a corner straight down
/// (5-Blade read around a cell: a point of light spreads into one with its corner up).
fn pentagon(rho: f32, dy: f32) -> Option<(f32, f32)> {
    let corner = |k: usize| {
        let a = std::f32::consts::TAU * k as f32 / 5.0;
        (-rho * a.sin(), rho * a.cos())
    };
    let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
    for k in 0..5 {
        let ((x0, y0), (x1, y1)) = (corner(k), corner(k + 1));
        if y0 != y1 && dy >= y0.min(y1) && dy <= y0.max(y1) {
            let x = x0 + (x1 - x0) * (dy - y0) / (y1 - y0);
            lo = lo.min(x);
            hi = hi.max(x);
        }
    }
    (lo <= hi).then_some((lo, hi))
}

/// The normalized bokeh blur of radius `rho` cells of weighted sums `cells` (`[r·w, g·w, b·w, w]`,
/// `lw × lh`), shaped by `place`'s bokeh: per row of the kernel, spans read from that row's prefix
/// sums, their end cells weighted by the fraction of them inside.
fn disc(cells: &[[f32; 4]], lw: usize, lh: usize, rho: f32, place: &Place) -> Rgb32f {
    let stride = lw + 1;
    let mut pre = vec![[0f64; 4]; stride * lh];
    crate::for_rows(&mut pre, stride, |y, p| {
        let Some(row) = cells.get(y * lw..(y + 1) * lw) else { return };
        let mut acc = [0f64; 4];
        for (x, c) in row.iter().enumerate() {
            for ch in 0..4 {
                acc[ch] += c[ch] as f64;
            }
            if let Some(slot) = p.get_mut(x + 1) {
                *slot = acc;
            }
        }
    });
    // (a disc past the grid reads nothing more)
    let rho = if rho.is_finite() { rho.clamp(0.0, lw.max(lh) as f32 + 1.0) } else { 0.0 };
    // one kernel for the whole grid, but Cat Eye's, which changes from cell to cell
    let mut fixed = Vec::new();
    let varies = place.bokeh == Bokeh::CatEye;
    if !varies {
        kernel(place.bokeh, rho, (0.0, 0.0), &mut fixed);
    }
    let mut out = Rgb32f::new(lw, lh);
    let (lwi, lhi) = (lw as isize, lh as isize);
    crate::for_rows(&mut out.data, lw, |y, row| {
        let mut own = Vec::new();
        for (x, px) in row.iter_mut().enumerate() {
            let spans = if varies {
                kernel(place.bokeh, rho, (place.x0 + x as f32 * place.step, place.y0 + y as f32 * place.step), &mut own);
                &own
            } else {
                &fixed
            };
            let x = x as isize;
            let mut acc = [0f64; 4];
            for s in spans {
                let yy = y as isize + s.dy;
                if yy < 0 || yy >= lhi {
                    continue;
                }
                let base = yy as usize * stride;
                let (a, b) = ((x + s.lo).max(0), (x + s.hi + 1).min(lwi));
                if a < b
                    && let (Some(pa), Some(pb)) = (pre.get(base + a as usize), pre.get(base + b as usize))
                {
                    for ch in 0..4 {
                        acc[ch] += s.wt * (pb[ch] - pa[ch]);
                    }
                }
                for &(dx, wt) in &s.ends {
                    let xx = x + dx;
                    if wt != 0.0
                        && xx >= 0
                        && xx < lwi
                        && let Some(c) = cells.get(yy as usize * lw + xx as usize)
                    {
                        for ch in 0..4 {
                            acc[ch] += wt * c[ch] as f64;
                        }
                    }
                }
            }
            *px = if acc[3] > 0.0 { std::array::from_fn(|c| (acc[c] / acc[3]) as f32) } else { [0.0; 3] };
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_develop::{MaskComponent, MaskOp};
    use lightcraft_geom::Point;

    thread_local! {
        /// How many subject estimates this thread has made.
        pub(super) static ESTIMATES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// Settings with the lens blur switched on at `amount`.
    fn on(amount: f64) -> DevelopSettings {
        let mut s = DevelopSettings::default();
        s.lens_blur.enabled = true;
        s.lens_blur.amount = amount;
        s
    }

    /// A frame for a `w × h` source rendered at its own size.
    fn frame(s: &DevelopSettings, w: usize, h: usize) -> Frame {
        Frame::new(w, h, s, true)
    }

    /// A radial mask around the centre (radius `r`, long-edge units).
    fn centre_mask(id: u32, r: f64) -> Mask {
        let mut m = Mask { id, ..Mask::default() };
        m.components.push(MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Radial { center: Point::new(0.5, 0.5), rx: r, ry: r, angle: 0.0, feather: 0.0, invert: false },
        });
        m
    }

    /// A black image with one bright point at `(px, py)` and white stripes in the left third.
    fn scene(w: usize, h: usize, px: usize, py: usize) -> Rgb32f {
        let mut img = Rgb32f::from_fn(w, h, |x, _| if x < w / 3 && x % 4 < 2 { [0.6; 3] } else { [0.02; 3] });
        img.set(px, py, [4.0; 3]);
        img
    }

    /// On a 60 MP export, the strongest global and per-mask settings keep a fixed-size disc kernel
    /// and every level's coarse grid within its cell budget, including an offset render window.
    #[test]
    fn large_image_blur_work_is_bounded() {
        let (w, h) = (9500, 6316);
        let long_edge = w.max(h) as f64;
        let s = on(100.0);
        let r = radius_px(&s, long_edge);
        assert!((r - (MAX_RADIUS * long_edge) as f32).abs() < 1e-3);

        let mut mask = Mask::default();
        mask.adjust.lens_blur = 100.0;
        assert!((mask_radius_px(&mask, long_edge) - r).abs() < 1e-3);

        let mut total_cells = 0usize;
        for k in 1..=LEVELS {
            let radius = r * k as f32 / LEVELS as f32;
            let (f, _, lw, lh) = level_grid(w, h, radius, (17, 29));
            let cells = lw.saturating_mul(lh);
            assert!(cells <= MAX_CELLS, "level {k}: {lw} × {lh} = {cells}");
            total_cells = total_cells.saturating_add(cells);
            assert!(radius / f as f32 <= DISC_CELLS);
        }
        assert!(total_cells <= LEVELS * MAX_CELLS);

        let (_, _, lw, lh) = level_grid(w, h, r, (w - 1, h - 1));
        assert!(lw.saturating_mul(lh) <= MAX_CELLS, "offset window: {lw} × {lh}");
    }

    /// Estimating the subject resamples the whole photo, so a drag of a slider that comes after the blur (its stage is
    /// cached) must not do it again (#5346); a change to the blur does.
    #[test]
    fn a_render_whose_blurred_stage_is_cached_makes_no_subject_estimate() {
        use crate::{RenderRequest, SourceInfo, StageCache, render, render_cached};
        let src = std::sync::Arc::new(Rgb32f::from_fn(96, 64, |x, y| if (32..64).contains(&x) && y > 16 { [0.6; 3] } else { [0.1; 3] }));
        let (info, req, cache) = (SourceInfo::default(), RenderRequest::fit(96, 64), StageCache::default());
        let made = |s: &DevelopSettings| {
            let before = ESTIMATES.with(std::cell::Cell::get);
            let image = render_cached(&src, &info, s, &req, &cache).image;
            let made = ESTIMATES.with(std::cell::Cell::get) - before;
            assert_eq!(image, render(&src, &info, s, &req).image);
            made
        };
        let mut s = on(60.0);
        assert_eq!(made(&s), 1);
        s.light.exposure = 1.0;
        assert_eq!(made(&s), 0, "exposure comes after the blur");
        s.lens_blur.amount = 30.0;
        assert_eq!(made(&s), 1, "another blur");
    }

    /// The exposure moves what a luminance range selects, so a blur that follows one is rendered again.
    #[test]
    fn a_cached_blur_follows_the_exposure_its_mask_selects_on() {
        use crate::{RenderRequest, SourceInfo, StageCache, render, render_cached};
        let src = std::sync::Arc::new(Rgb32f::from_fn(96, 64, |x, y| if (x / 4 + y / 4) % 2 == 0 { [0.6; 3] } else { [0.3; 3] }));
        let shape = MaskShape::LuminanceRange { lo: 0.5, hi: 1.0, lo_feather: 0.1, hi_feather: 0.1 };
        let range = Mask { id: 7, components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape }], ..Mask::default() };
        let mut focused = on(60.0);
        focused.lens_blur.focus_mask = Some(7);
        focused.lens_blur.transition = 0.0;
        focused.masks.push(range.clone());
        let mut blurring = DevelopSettings::default();
        blurring.masks.push(range);
        blurring.masks[0].adjust.lens_blur = 60.0;
        for (name, mut s) in [("focus mask", focused), ("blurring mask", blurring)] {
            let (info, req, cache) = (SourceInfo::default(), RenderRequest::fit(96, 64), StageCache::default());
            render_cached(&src, &info, &s, &req, &cache);
            // the range takes in both tones before, neither after
            s.light.exposure = -5.0;
            assert!(render_cached(&src, &info, &s, &req, &cache).image == render(&src, &info, &s, &req).image, "{name}");
        }
    }

    #[test]
    fn a_negatives_subject_is_estimated_on_the_positive() {
        use crate::negative::{positive, scan_of};
        // stripes on the scan that both convert to white: contrast everywhere on the scan, none
        // in the positive (up to process V48, which clips them there)
        let (a, b) = (scan_of([1.0; 3]), scan_of([1.4; 3]));
        let scan = Rgb32f::from_fn(384, 256, |x, _| if x % 8 < 4 { a } else { b });
        let off = DevelopSettings { process: lightcraft_develop::Process::V48.version(), ..on(50.0) };
        let mut converting = off.clone();
        converting.negative.enabled = true;
        let estimate = |img: &Rgb32f, s: &DevelopSettings| subject_estimate(img, s, None).unwrap().plane.data;
        let apart = |p: &[f32], q: &[f32]| p.iter().zip(q).map(|(p, q)| (p - q).abs()).fold(0.0f32, f32::max);
        let of_positive = estimate(&positive(&scan, &converting), &off);
        assert!(apart(&of_positive, &estimate(&scan, &off)) > 0.5, "the fixture tells the scan from the positive");
        assert!(apart(&estimate(&scan, &converting), &of_positive) < 0.05);
    }

    #[test]
    fn a_negatives_subject_point_is_found_on_the_positive() {
        use crate::negative::{positive, scan_of};
        // stripes on the scan that both convert to white, and one off-centre square that stays
        // grey: the positive's only contrast is the square (up to process V48, which clips the stripes there)
        let (a, b, square) = (scan_of([1.0; 3]), scan_of([1.4; 3]), scan_of([0.5; 3]));
        let scan = Rgb32f::from_fn(384, 256, |x, y| {
            if (276..346).contains(&x) && (141..205).contains(&y) {
                square
            } else if x % 8 < 4 {
                a
            } else {
                b
            }
        });
        let off = DevelopSettings { process: lightcraft_develop::Process::V48.version(), ..on(50.0) };
        let mut converting = off.clone();
        converting.negative.enabled = true;
        let point = |img: &Rgb32f, s: &DevelopSettings| subject_point(img, s, None).unwrap();
        let apart = |p: Point, q: Point| (p.x - q.x).hypot(p.y - q.y);
        let of_positive = point(&positive(&scan, &converting), &off);
        assert!(apart(of_positive, point(&scan, &off)) > 0.1, "the fixture tells the scan from the positive");
        assert!(apart(point(&scan, &converting), of_positive) < 0.05);
    }

    /// Switched off, at Amount 0 or with the section's eye closed, the photo is untouched.
    #[test]
    fn off_amount_zero_or_section_hidden_changes_nothing() {
        let img = scene(64, 48, 50, 10);
        for s in [DevelopSettings::default(), on(0.0), {
            let mut s = on(80.0);
            s.set_section_enabled("lensBlur", false);
            s
        }] {
            let mut out = img.clone();
            apply(&mut out, &s, &frame(&s, 64, 48), 64.0, None);
            assert_eq!(out, img);
            assert_eq!(key(&s, 1), "");
        }
    }

    /// An out-of-focus point of light spreads into a disc of the expected radius and keeps its energy.
    #[test]
    fn out_of_focus_point_becomes_a_disc_and_keeps_its_energy() {
        let (w, h) = (200, 200);
        let mut s = on(100.0);
        // in focus: a small disc in the middle; the point sits far outside it
        s.masks.push(centre_mask(7, 0.05));
        s.lens_blur.focus_mask = Some(7);
        let mut img = Rgb32f::filled(w, h, [0.0; 3]);
        img.set(40, 40, [100.0; 3]);
        let before: f32 = img.data.iter().map(|c| c[1]).sum();
        apply(&mut img, &s, &frame(&s, w, h), w as f64, None);
        let r = radius_px(&s, w as f64);
        assert!((r - 7.0).abs() < 1e-3, "{r}");
        // spread over a disc: inside it lit, well outside it dark, the centre no longer a spike
        let at = |x: usize, y: usize| img.get(x, y)[1];
        assert!(at(40, 40) < 10.0, "{}", at(40, 40));
        for (x, y) in [(44, 40), (40, 36), (37, 43)] {
            assert!(at(x, y) > 0.2, "({x}, {y}) {}", at(x, y));
        }
        for (x, y) in [(52, 40), (40, 28), (50, 50)] {
            assert!(at(x, y) < 0.05, "({x}, {y}) {}", at(x, y));
        }
        let after: f32 = img.data.iter().map(|c| c[1]).sum();
        assert!((after - before).abs() / before < 0.15, "{before} → {after}");
    }

    /// What is in focus stays sharp, and its brightness doesn't bleed into the blurred background as a halo.
    #[test]
    fn the_focus_stays_sharp_and_does_not_bleed_into_the_background() {
        let (w, h) = (160, 160);
        let mut s = on(100.0);
        s.masks.push(centre_mask(3, 0.2));
        s.lens_blur.focus_mask = Some(3);
        // a bright subject filling the focus (a disc of 30 px; the focus is 32 px), grey stripes
        // around it
        let mut img = Rgb32f::from_fn(w, h, |x, y| {
            let d = ((x as f32 + 0.5 - 80.0).powi(2) + (y as f32 + 0.5 - 80.0).powi(2)).sqrt();
            if d < 30.0 {
                [2.0; 3]
            } else if x % 4 < 2 {
                [0.3; 3]
            } else {
                [0.1; 3]
            }
        });
        let src = img.clone();
        apply(&mut img, &s, &frame(&s, w, h), w as f64, None);
        // the subject is untouched
        assert_eq!(img.get(80, 80), src.get(80, 80));
        assert_eq!(img.get(60, 70), src.get(60, 70));
        // the background's stripes are smoothed out…
        let row: Vec<f32> = (4..40).map(|x| img.get(x, 10)[1]).collect();
        let (lo, hi) = row.iter().fold((f32::MAX, f32::MIN), |(a, b), v| (a.min(*v), b.max(*v)));
        assert!(hi - lo < 0.04, "{lo}..{hi}");
        // …to their mean, also 5 px from the bright subject (within the blur's reach): no halo
        let near = img.get(45, 80)[1];
        assert!((near - 0.2).abs() < 0.04, "{near}");
    }

    /// Boost brightens the blurred highlights only: a mid-grey background stays as it is.
    #[test]
    fn boost_brightens_bokeh_only() {
        let (w, h) = (120, 120);
        let mut s = on(60.0);
        s.masks.push(centre_mask(1, 0.05));
        s.lens_blur.focus_mask = Some(1);
        let mut img = Rgb32f::filled(w, h, [0.1; 3]);
        img.set(20, 20, [8.0; 3]);
        let (mut plain, mut boosted) = (img.clone(), img.clone());
        apply(&mut plain, &s, &frame(&s, w, h), w as f64, None);
        s.lens_blur.boost = 100.0;
        apply(&mut boosted, &s, &frame(&s, w, h), w as f64, None);
        assert!(boosted.get(22, 20)[0] > plain.get(22, 20)[0] * 2.0, "{} vs {}", boosted.get(22, 20)[0], plain.get(22, 20)[0]);
        // a mid-grey background stays as it is
        assert!((boosted.get(100, 100)[0] - plain.get(100, 100)[0]).abs() < 1e-4);
    }

    /// A small preview and a full-size export blur alike (the radius is relative to the long edge).
    #[test]
    fn previews_and_exports_blur_alike() {
        // the same photo at two sizes: the blur scales with the long edge
        let s = on(100.0);
        let big = scene(240, 180, 200, 30);
        let small = Rgb32f::from_fn(120, 90, |x, y| {
            let p = |dx, dy| big.get(2 * x + dx, 2 * y + dy);
            let q = [p(0, 0), p(1, 0), p(0, 1), p(1, 1)];
            std::array::from_fn(|c| q.iter().map(|v| v[c]).sum::<f32>() / 4.0)
        });
        let (mut a, mut b) = (big.clone(), small.clone());
        apply(&mut a, &s, &frame(&s, 240, 180), 240.0, None);
        apply(&mut b, &s, &frame(&s, 120, 90), 120.0, None);
        let mut diff = 0.0;
        for y in 0..90 {
            for x in 0..120 {
                let d = a.get(2 * x, 2 * y)[1] - b.get(x, y)[1];
                diff += d.abs();
            }
        }
        let mean = diff / (120.0 * 90.0);
        assert!(mean < 0.02, "{mean}");
    }

    /// Brush Refinement: a Focus stroke keeps what it covers sharp, a Blur stroke blurs what it
    /// covers even inside the focus.
    #[test]
    fn focus_and_blur_brushes_refine_the_focus() {
        let (w, h) = (160, 120);
        let img = Rgb32f::from_fn(w, h, |x, _| if x % 4 < 2 { [0.3; 3] } else { [0.1; 3] });
        let mut s = on(100.0);
        // in focus: the middle
        s.masks.push(centre_mask(5, 0.15));
        s.lens_blur.focus_mask = Some(5);
        let dab = |x: f64, y: f64| BrushStroke { points: vec![Point::new(x, y)], size: 0.08, feather: 0.0, ..BrushStroke::default() };
        // Focus brush on the top-left corner (out of focus otherwise), Blur brush on the centre
        s.lens_blur.focus_strokes.push(dab(0.1, 0.12));
        s.lens_blur.blur_strokes.push(dab(0.5, 0.5));
        let mut out = img.clone();
        apply(&mut out, &s, &frame(&s, w, h), w as f64, None);
        let stripes = |o: &Rgb32f, cx: usize, cy: usize| {
            let v: Vec<f32> = (cx - 4..cx + 4).map(|x| o.get(x, cy)[1]).collect();
            v.iter().fold(f32::MIN, |a, b| a.max(*b)) - v.iter().fold(f32::MAX, |a, b| a.min(*b))
        };
        // the corner the Focus brush painted keeps its stripes; one it didn't is smooth
        assert!(stripes(&out, 16, 14) > 0.15, "{}", stripes(&out, 16, 14));
        assert!(stripes(&out, 140, 100) < 0.05, "{}", stripes(&out, 140, 100));
        // the centre is in focus, but the Blur brush wins
        assert!(stripes(&out, 80, 60) < 0.05, "{}", stripes(&out, 80, 60));
        // without the strokes, the centre stays sharp
        let mut plain = s.clone();
        plain.lens_blur.focus_strokes.clear();
        plain.lens_blur.blur_strokes.clear();
        let mut out = img.clone();
        apply(&mut out, &plain, &frame(&plain, w, h), w as f64, None);
        assert!(stripes(&out, 80, 60) > 0.15);
        assert_ne!(key(&plain, 1), key(&s, 1));
    }

    /// Without a focus mask, a fixed shape keeps a circle, a wide or a tall oval sharp in the
    /// middle: a wide one reaches farther sideways than up, a tall one the other way round.
    #[test]
    fn fixed_focus_shapes() {
        use lightcraft_develop::FocusShape;
        let (w, h) = (300, 300);
        let s0 = on(100.0);
        let fr = frame(&s0, w, h);
        let img = Rgb32f::filled(w, h, [0.2; 3]);
        let alpha = |shape: FocusShape| {
            let mut s = s0.clone();
            s.lens_blur.shape = shape;
            focus(&img, &s, &fr, None)
        };
        // sideways and upwards from the centre, 0.2 of the long edge away
        let side = |a: &Plane| a.get(150 + 60, 150);
        let up = |a: &Plane| a.get(150, 150 - 60);
        let (round, wide, tall) = (alpha(FocusShape::Round), alpha(FocusShape::Wide), alpha(FocusShape::Tall));
        for a in [&round, &wide, &tall] {
            assert!(a.get(150, 150) > 0.99, "the middle is in focus");
            assert!(a.get(5, 5) < 0.01, "a corner isn't");
        }
        assert!((side(&round) - up(&round)).abs() < 0.05);
        assert!(side(&wide) > 0.9 && up(&wide) < 0.1, "{} {}", side(&wide), up(&wide));
        assert!(up(&tall) > 0.9 && side(&tall) < 0.1, "{} {}", side(&tall), up(&tall));
        // moved and resized: the area follows; hostile values are tamed
        let mut s = s0.clone();
        s.lens_blur.shape = FocusShape::Round;
        s.lens_blur.area = Some(lightcraft_develop::FocusArea { center: Point::new(0.2, 0.2), rx: 0.1, ry: 0.1 });
        let a = focus(&img, &s, &fr, None);
        assert!(a.get(60, 60) > 0.99 && a.get(150, 150) < 0.01, "moved to the top left");
        s.lens_blur.area = Some(lightcraft_develop::FocusArea { center: Point::new(f64::NAN, 9e9), rx: f64::INFINITY, ry: -3.0 });
        let a = focus(&img, &s, &fr, None);
        assert!(a.data.iter().all(|v| v.is_finite()));
        // an unknown shape in the JSON reads as Auto (never an error)
        let b: lightcraft_develop::LensBlur = serde_json::from_value(serde_json::json!({"shape": "hexagon"})).unwrap();
        assert_eq!(b.shape, FocusShape::Auto);
    }

    /// With a Transition the blur grows with the distance from the focus, as a lens renders what
    /// is near the subject: soft right beside it, full far away. At 0 it is a sharp cut.
    #[test]
    fn the_blur_grows_away_from_the_focus() {
        let (w, h) = (400, 200);
        // wide stripes: how much of them a blur leaves says how large it is
        let img = Rgb32f::from_fn(w, h, |x, _| if (x / 12) % 2 == 0 { [0.3; 3] } else { [0.1; 3] });
        let mut s = on(100.0);
        // in focus: a disc left of centre
        let mut m = centre_mask(2, 0.08);
        if let MaskShape::Radial { center, .. } = &mut m.components[0].shape {
            *center = Point::new(0.2, 0.5);
        }
        s.masks.push(m);
        s.lens_blur.focus_mask = Some(2);
        // how much detail is left (stripe contrast) around x, on the middle row
        let detail = |o: &Rgb32f, x: usize| {
            let v: Vec<f32> = (x - 12..x + 12).map(|x| o.get(x, 100)[1]).collect();
            v.iter().fold(f32::MIN, |a, b| a.max(*b)) - v.iter().fold(f32::MAX, |a, b| a.min(*b))
        };
        let render = |t: f64| {
            let mut s = s.clone();
            s.lens_blur.transition = t;
            let mut o = img.clone();
            apply(&mut o, &s, &frame(&s, w, h), w as f64, None);
            o
        };
        let (soft, cut) = (render(100.0), render(0.0));
        // the focus disc ends at x ≈ 112 (the ramp is 60 px long): just past it, then farther
        let (near, mid, far) = (detail(&soft, 130), detail(&soft, 150), detail(&soft, 330));
        assert!(near > mid + 0.02 && mid > far + 0.02, "{near} > {mid} > {far}");
        // a sharp cut blurs right beside the focus as much as far away
        let cut_near = detail(&cut, 130);
        assert!((cut_near - detail(&cut, 330)).abs() < 0.02 && near > cut_near + 0.05, "{cut_near} vs {near}");
        // the focus itself stays sharp either way
        assert!(detail(&soft, 70) > 0.19 && detail(&cut, 70) > 0.19);
    }

    /// A focus mask whose AI selection isn't computed yet (Find Subject still running) leaves the
    /// subject estimate in focus: the photo is never blurred all over meanwhile.
    #[test]
    fn a_pending_ai_focus_mask_falls_back_to_the_subject_estimate() {
        let (w, h) = (160, 120);
        let img = Rgb32f::from_fn(w, h, |x, _| if x % 4 < 2 { [0.3; 3] } else { [0.1; 3] });
        let mut s = on(100.0);
        let mut m = Mask { id: 9, ..Mask::default() };
        let pending = MaskShape::Object { hint: vec![], exclude: vec![], seg: None, detail: vec![], edge: 0.0 };
        m.components.push(MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: pending });
        assert!(awaiting_ai(&m));
        s.masks.push(m);
        s.lens_blur.focus_mask = Some(9);
        let mut subject = s.clone();
        subject.lens_blur.focus_mask = None;
        let (mut a, mut b) = (img.clone(), img.clone());
        apply(&mut a, &s, &frame(&s, w, h), w as f64, None);
        apply(&mut b, &subject, &frame(&subject, w, h), w as f64, None);
        assert_eq!(a, b, "the same as no focus mask");
        // the middle (the estimate's subject) keeps its stripes
        let v: Vec<f32> = (76..84).map(|x| a.get(x, 60)[1]).collect();
        assert!(v.iter().fold(f32::MIN, |p, q| p.max(*q)) - v.iter().fold(f32::MAX, |p, q| p.min(*q)) > 0.1, "{v:?}");
    }

    #[test]
    fn lens_blur_shares_the_local_mask_budget() {
        // A small window at the centre of a full output with room for one mask.
        let (fw, fh) = (30_000, 20_000);
        let win = crate::PixelWindow { x: fw / 2 - 80, y: fh / 2 - 60, w: 160, h: 120 };
        let mut s = DevelopSettings::default();
        let frame = frame(&s, fw, fh).window(fw, fh, win);
        let limit = masks::max_masks(&frame, win.w, win.h);
        assert_eq!(limit, 1);
        let mut blur = centre_mask(3, 0.2);
        blur.adjust.lens_blur = 100.0;
        let mut hidden = centre_mask(1, 0.2);
        hidden.visible = false;
        s.masks = vec![hidden, Mask::default(), blur];
        let img = Rgb32f::from_fn(win.w, win.h, |x, _| if x % 4 < 2 { [0.3; 3] } else { [0.1; 3] });
        let render = |s: &DevelopSettings| {
            let mut out = img.clone();
            apply(&mut out, s, &frame, 160.0, None);
            out
        };
        assert!(renders(&s, limit) && !key(&s, limit).is_empty());
        assert!(render(&s) != img);
        assert_ne!(window_for_reads(&s, limit, fw, fh, 160.0, win), win);

        // A visible mask consumes the slot even when it only adjusts exposure.
        let mut first = centre_mask(2, 0.2);
        first.adjust.exposure = 1.0;
        s.masks.insert(2, first);
        assert!(!renders(&s, limit) && key(&s, limit).is_empty());
        assert!(render(&s) == img, "an over-budget mask blurred the image");
        assert_eq!(window_for_reads(&s, limit, fw, fh, 160.0, win), win);
    }

    /// A mask with Lens Blur blurs what it selects and nothing else; hidden, it blurs nothing.
    #[test]
    fn a_mask_blurs_only_what_it_selects() {
        let (w, h) = (160, 120);
        // vertical stripes everywhere
        let img = Rgb32f::from_fn(w, h, |x, _| if x % 4 < 2 { [0.3; 3] } else { [0.1; 3] });
        let mut s = DevelopSettings::default();
        // the left half (a linear gradient with a short ramp in the middle)
        let mut m = Mask { id: 2, ..Mask::default() };
        m.components.push(MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Linear { start: Point::new(0.45, 0.5), end: Point::new(0.55, 0.5) },
        });
        m.adjust.lens_blur = 100.0;
        s.masks.push(m);
        assert!(renders(&s, 1) && !active(&s) && !key(&s, 1).is_empty());
        let mut out = img.clone();
        apply(&mut out, &s, &frame(&s, w, h), w as f64, None);
        // left: the stripes are smoothed to their mean
        let left: Vec<f32> = (8..50).map(|x| out.get(x, 60)[1]).collect();
        let (lo, hi) = left.iter().fold((f32::MAX, f32::MIN), |(a, b), v| (a.min(*v), b.max(*v)));
        assert!(hi - lo < 0.05 && (lo + hi) / 2.0 > 0.15 && (lo + hi) / 2.0 < 0.25, "{lo}..{hi}");
        // right: untouched
        for x in 100..150 {
            assert_eq!(out.get(x, 60), img.get(x, 60), "x {x}");
        }
        // the window grows by the mask's blur
        let win = crate::PixelWindow { x: 60, y: 40, w: 20, h: 20 };
        assert!(window_for_reads(&s, 1, w, h, w as f64, win).w > 20);
        // hidden or at 0: nothing
        for change in [|m: &mut Mask| m.visible = false, |m: &mut Mask| m.adjust.lens_blur = 0.0, |m: &mut Mask| m.adjust.lens_blur_off = true] {
            let mut t = s.clone();
            change(&mut t.masks[0]);
            let mut out = img.clone();
            apply(&mut out, &t, &frame(&t, w, h), w as f64, None);
            assert_eq!(out, img);
            assert!(!renders(&t, 1) && key(&t, 1).is_empty());
        }
    }

    /// A mask's Lens Blur block can blur what the mask leaves out, and its Transition makes that
    /// blur grow away from what stays sharp.
    #[test]
    fn a_mask_blurs_its_outside_gradually() {
        let (w, h) = (320, 120);
        let img = Rgb32f::from_fn(w, h, |x, _| if x % 4 < 2 { [0.3; 3] } else { [0.1; 3] });
        let mut s = DevelopSettings::default();
        // the left third selected
        let mut m = Mask { id: 2, ..Mask::default() };
        m.components.push(MaskComponent {
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Linear { start: Point::new(0.30, 0.5), end: Point::new(0.34, 0.5) },
        });
        m.adjust.lens_blur = 100.0;
        m.adjust.lens_blur_outside = true;
        s.masks.push(m);
        // how much of the stripes is left around column x
        let spread = |out: &Rgb32f, x: usize| {
            let v: Vec<f32> = (x..x + 8).map(|x| out.get(x, 60)[1]).collect();
            v.iter().fold(f32::MIN, |a, b| a.max(*b)) - v.iter().fold(f32::MAX, |a, b| a.min(*b))
        };
        let mut sharp_cut = img.clone();
        apply(&mut sharp_cut, &s, &frame(&s, w, h), w as f64, None);
        // the selection stays sharp, the rest is blurred
        for x in 8..80 {
            assert_eq!(sharp_cut.get(x, 60), img.get(x, 60), "x {x}");
        }
        assert!(spread(&sharp_cut, 150) < 0.05 && spread(&sharp_cut, 290) < 0.05);
        // with a Transition, near the selection keeps more of the stripes than far from it
        s.masks[0].adjust.lens_blur_transition = 100.0;
        s.masks[0].adjust.lens_blur_boost = 50.0;
        let mut gradual = img.clone();
        apply(&mut gradual, &s, &frame(&s, w, h), w as f64, None);
        assert!(spread(&gradual, 112) > spread(&sharp_cut, 112) + 0.02, "{} vs {}", spread(&gradual, 112), spread(&sharp_cut, 112));
        assert!(spread(&gradual, 112) > spread(&gradual, 290), "{} vs {}", spread(&gradual, 112), spread(&gradual, 290));
        // the window reads farther with the transition
        let win = crate::PixelWindow { x: 200, y: 40, w: 20, h: 20 };
        let mut no_t = s.clone();
        no_t.masks[0].adjust.lens_blur_transition = 0.0;
        assert!(window_for_reads(&s, 1, w, h, w as f64, win).w > window_for_reads(&no_t, 1, w, h, w as f64, win).w);
        // at Amount 0 the outside isn't blurred either
        s.masks[0].adjust.amount = 0.0;
        let mut out = img.clone();
        apply(&mut out, &s, &frame(&s, w, h), w as f64, None);
        assert_eq!(out, img);
        // hostile values
        s.masks[0].adjust.amount = f64::NAN;
        s.masks[0].adjust.lens_blur_transition = f64::INFINITY;
        s.masks[0].adjust.lens_blur_boost = f64::NAN;
        let mut out = img.clone();
        apply(&mut out, &s, &frame(&s, w, h), w as f64, None);
        assert!(out.data.iter().all(|p| p.iter().all(|v| v.is_finite())));
    }

    /// The subject point lands on a person matte when the photo carries one, and is always inside
    /// the photo; an empty source has none.
    #[test]
    fn subject_point_finds_the_person_matte() {
        use crate::masks::{MatteKind, Mattes};
        let s = DevelopSettings::default();
        let src = Rgb32f::filled(300, 200, [0.2; 3]);
        // a person in the top-right corner, far from the centre the heuristic favours
        let mut person = lightcraft_raster::Image::<u8>::new(300, 200);
        for y in 10..60 {
            for x in 220..290 {
                person.set(x, y, 255);
            }
        }
        let mut mattes = Mattes::default();
        mattes.push(MatteKind::Person, person);
        let p = subject_point(&src, &s, Some(&mattes)).unwrap();
        assert!(p.x > 0.72 && p.x < 0.97 && p.y > 0.04 && p.y < 0.3, "{p:?}");
        // without mattes: somewhere in the photo (the heuristic's centre-weighted peak)
        let p = subject_point(&src, &s, None).unwrap();
        assert!((0.0..=1.0).contains(&p.x) && (0.0..=1.0).contains(&p.y), "{p:?}");
        assert!(subject_point(&Rgb32f::new(0, 0), &s, None).is_none());
    }

    /// One level gathered cell by cell, as the one-pass fill replaced it: the reference for [`levels_banded`].
    fn level_reference(img: &Rgb32f, coc: &[f32], k: usize, r: f32, gain: &(impl Fn([f32; 3]) -> f32 + Sync), origin: (usize, usize)) -> Level {
        let (w, h) = (img.width, img.height);
        let radius = r * k as f32 / LEVELS as f32;
        let (f, shift, lw, lh) = level_grid(w, h, radius, origin);
        let (grid_w, grid_h) = (w.saturating_add(shift.0), h.saturating_add(shift.1));
        // a pixel counts in this level when its own circle of confusion reaches it
        let (lo, hi) = ((k - 1) as f32 / LEVELS as f32, k as f32 / LEVELS as f32);
        let mut cells = vec![[0f32; 4]; lw * lh];
        crate::for_rows(&mut cells, lw, |cy, row| {
            for (cx, cell) in row.iter_mut().enumerate() {
                let mut acc = [0f32; 4];
                for vy in cy * f..((cy + 1) * f).min(grid_h) {
                    for vx in cx * f..((cx + 1) * f).min(grid_w) {
                        let (Some(x), Some(y)) = (vx.checked_sub(shift.0), vy.checked_sub(shift.1)) else { continue };
                        let i = y * w + x;
                        let (Some(c), Some(d)) = (img.data.get(i), coc.get(i)) else { continue };
                        // (a non-finite pixel would spread over the whole disc: left out)
                        if !c.iter().all(|v| v.is_finite()) {
                            continue;
                        }
                        let wt = FOCUS_WEIGHT + smooth(lo, hi, *d);
                        let g = gain(*c) * wt;
                        acc = [acc[0] + c[0] * g, acc[1] + c[1] * g, acc[2] + c[2] * g, acc[3] + wt];
                    }
                }
                *cell = acc;
            }
        });
        let place = Aperture { bokeh: Bokeh::Circle, full: (w as f32, h as f32) }.place(f, shift, origin);
        Level { img: disc(&cells, lw, lh, radius / f as f32, &place), f, shift }
    }

    /// The one-pass fill of all four levels matches gathering each level on its own: bands that
    /// cut cells, a window origin, a non-finite pixel and a varying circle of confusion included.
    #[test]
    fn one_pass_levels_match_gathering_each_level_alone() {
        let (w, h) = (300, 200);
        let mut img = scene(w, h, 150, 100);
        img.set(40, 30, [3.0, 2.0, 1.0]);
        img.set(251, 177, [6.0; 3]);
        img.set(120, 60, [f32::NAN, 0.5, 0.5]);
        let coc: Vec<f32> = (0..w * h).map(|i| ((i % w) as f32 / w as f32 + (i / w) as f32 / h as f32) / 2.0).collect();
        let (r, origin) = (200.0, (37, 53));
        let gain = |c: [f32; 3]| 1.0 + BOOST_GAIN * 0.7 * smooth(0.5, 1.0, lightcraft_color::luminance_2020(c));
        let merged = levels_banded(&img, &coc, r, &gain, origin, Aperture { bokeh: Bokeh::Circle, full: (w as f32, h as f32) }, 7);
        assert_eq!(merged.len(), LEVELS);
        let mut scales = Vec::new();
        for (i, m) in merged.iter().enumerate() {
            let alone = level_reference(&img, &coc, i + 1, r, &gain, origin);
            assert_eq!((m.f, m.shift), (alone.f, alone.shift), "level {}", i + 1);
            assert_eq!(m.img.data.len(), alone.img.data.len());
            for (a, b) in m.img.data.iter().flatten().zip(alone.img.data.iter().flatten()) {
                assert!((a - b).abs() <= 1e-5 * a.abs().max(b.abs()) + 1e-6, "level {}: {a} vs {b}", i + 1);
            }
            scales.push(m.f);
        }
        assert!(scales.windows(2).all(|p| p[0] < p[1]), "the levels share a grid: {scales:?}");
    }

    /// The disc blur as it was before bokeh shapes: the reference a Circle must match bit for bit.
    fn disc_reference(cells: &[[f32; 4]], lw: usize, lh: usize, rho: f32) -> Rgb32f {
        let stride = lw + 1;
        let mut pre = vec![[0f64; 4]; stride * lh];
        for y in 0..lh {
            let mut acc = [0f64; 4];
            for x in 0..lw {
                for ch in 0..4 {
                    acc[ch] += cells[y * lw + x][ch] as f64;
                }
                pre[y * stride + x + 1] = acc;
            }
        }
        let rho = if rho.is_finite() { rho.clamp(0.0, lw.max(lh) as f32 + 1.0) } else { 0.0 };
        let n = rho.ceil() as isize;
        let spans: Vec<(isize, isize, f64)> = (-n..=n)
            .filter_map(|dy| {
                let q = rho * rho - (dy * dy) as f32;
                (q >= 0.0).then(|| (dy, q.sqrt().floor() as isize, (q.sqrt() - q.sqrt().floor()) as f64))
            })
            .collect();
        Rgb32f::from_fn(lw, lh, |x, y| {
            let (x, mut acc) = (x as isize, [0f64; 4]);
            for &(dy, hw, fr) in &spans {
                let yy = y as isize + dy;
                if yy < 0 || yy >= lh as isize {
                    continue;
                }
                let (a, b) = ((x - hw).max(0), (x + hw + 1).min(lw as isize));
                if a < b {
                    for ch in 0..4 {
                        acc[ch] += pre[yy as usize * stride + b as usize][ch] - pre[yy as usize * stride + a as usize][ch];
                    }
                }
                if fr > 0.0 {
                    for xx in [x - hw - 1, x + hw + 1] {
                        if xx >= 0 && xx < lw as isize {
                            for ch in 0..4 {
                                acc[ch] += fr * cells[yy as usize * lw + xx as usize][ch] as f64;
                            }
                        }
                    }
                }
            }
            if acc[3] > 0.0 { std::array::from_fn(|c| (acc[c] / acc[3]) as f32) } else { [0.0; 3] }
        })
    }

    /// Settings that never pick a shape render exactly as before: a Circle is the old disc, bit
    /// for bit, at whole, fractional and clamped radii.
    #[test]
    fn a_circle_is_the_disc_it_always_was() {
        let (lw, lh) = (37, 23);
        let cells: Vec<[f32; 4]> = (0..lw * lh)
            .map(|i| {
                let w = 0.1 + (i * 7 % 13) as f32 / 13.0;
                let v = (i * 31 % 17) as f32 / 4.0;
                [v * w, 0.5 * v * w, 0.25 * w, w]
            })
            .collect();
        let place = Aperture { bokeh: Bokeh::Circle, full: (lw as f32, lh as f32) }.place(1, (0, 0), (0, 0));
        for rho in [0.0, 0.4, 1.0, 2.5, 5.999, 8.0, 100.0, f32::NAN] {
            assert_eq!(disc(&cells, lw, lh, rho, &place), disc_reference(&cells, lw, lh, rho), "rho {rho}");
        }
    }

    /// One bright cell on an even grid spread by the kernel of radius `rho` (cells): the shape a
    /// point of light takes, as a brightness per cell, for a bokeh placed at `at` in the frame.
    fn footprint(bokeh: Bokeh, rho: f32, at: (f32, f32)) -> (usize, Vec<f32>) {
        // wide enough that no kernel around a lit cell is cut off by the grid's edge
        let side = 4 * rho.ceil() as usize + 9;
        let c = side / 2;
        let mut cells = vec![[0.0, 0.0, 0.0, 1.0]; side * side];
        cells[c * side + c] = [100.0, 100.0, 100.0, 1.0];
        let place = Place { bokeh, x0: at.0, y0: at.1, step: 0.0 };
        (side, disc(&cells, side, side, rho, &place).data.iter().map(|p| p[1]).collect())
    }

    /// A point of light spreads into each bokeh's shape, keeps its energy, and stays within the
    /// disc's radius (so the blur's reach and cost are the disc's).
    #[test]
    fn each_bokeh_spreads_a_point_into_its_shape() {
        let rho = 24.0;
        let lit = |f: &(usize, Vec<f32>), dx: isize, dy: isize| {
            let c = (f.0 / 2) as isize;
            f.1[((c + dy) * f.0 as isize + c + dx) as usize]
        };
        for b in Bokeh::ALL {
            for at in [(0.0, 0.0), (-0.7, -0.7), (0.9, 0.1)] {
                let f = footprint(b, rho, at);
                let total: f32 = f.1.iter().sum();
                assert!((total - 100.0).abs() < 0.5, "{b:?} at {at:?}: {total}");
                let c = (f.0 / 2) as isize;
                for (i, v) in f.1.iter().enumerate() {
                    let (dx, dy) = ((i % f.0) as isize - c, (i / f.0) as isize - c);
                    if ((dx * dx + dy * dy) as f32).sqrt() > rho + 1.5 {
                        assert!(*v == 0.0, "{b:?} lit outside the disc at ({dx}, {dy})");
                    }
                }
            }
        }
        let centre = (0.0, 0.0);
        let circle = footprint(Bokeh::Circle, rho, centre);
        for (dx, dy) in [(20, 0), (-20, 0), (0, 20), (0, -20), (14, 14)] {
            assert!(lit(&circle, dx, dy) > 0.0, "circle ({dx}, {dy})");
        }
        // Ring and Bubble: a rim brighter than the middle, Ring's middle the darker
        let (ring, bubble) = (footprint(Bokeh::Ring, rho, centre), footprint(Bokeh::Bubble, rho, centre));
        assert!(lit(&ring, 0, 0) < 0.3 * lit(&ring, 22, 0), "{} vs {}", lit(&ring, 0, 0), lit(&ring, 22, 0));
        assert!(lit(&bubble, 0, 0) < lit(&bubble, 22, 0));
        assert!(lit(&ring, 0, 0) / lit(&ring, 22, 0) < lit(&bubble, 0, 0) / lit(&bubble, 22, 0));
        // the rim's top is as round as its side, not a cell sticking out
        for f in [&ring, &bubble] {
            assert!(lit(f, 0, -24) < 0.5 * lit(f, 24, 0) && lit(f, 0, 24) < 0.5 * lit(f, -24, 0));
        }
        assert!((lit(&circle, 0, 0) - lit(&circle, 22, 0)).abs() < 1e-4, "a circle is even");
        // 5-Blade: a pentagon with a corner up: it reaches higher than it reaches down, and its
        // corner is narrower than its base
        let blades = footprint(Bokeh::Blades5, rho, centre);
        assert!(lit(&blades, 0, -22) > 0.0 && lit(&blades, 0, 22) == 0.0);
        assert!(lit(&blades, 12, -18) == 0.0 && lit(&blades, 12, 18) > 0.0);
        // Cat Eye: round in the middle; towards a corner narrower along the line from the middle
        // than across it
        let round = footprint(Bokeh::CatEye, rho, centre);
        for (dx, dy) in [(20, 0), (14, 14), (5, 17)] {
            assert!(lit(&round, dx, dy) > 0.0 && (lit(&round, dx, dy) - lit(&round, dy, dx)).abs() < 1e-4, "({dx}, {dy})");
        }
        let eye = footprint(Bokeh::CatEye, rho, (-0.7, -0.7));
        assert!(lit(&eye, 13, -13) > 0.0 && lit(&eye, -13, 13) > 0.0, "across");
        assert!(lit(&eye, -13, -13) == 0.0 && lit(&eye, 13, 13) == 0.0, "along");
        // the same at the opposite side of the frame
        let other = footprint(Bokeh::CatEye, rho, (0.7, 0.7));
        assert_eq!(lit(&other, -13, 13), lit(&eye, -13, 13));
    }

    /// A zoomed view places Cat Eye's cells where the whole render does: the place depends on the
    /// cell's pixels in the whole output, not on the window.
    #[test]
    fn cat_eye_is_placed_by_the_whole_frame() {
        let (aperture, f) = (Aperture { bokeh: Bokeh::CatEye, full: (960.0, 640.0) }, 6);
        let whole = aperture.place(f, (0, 0), (0, 0));
        let origin = (301, 181);
        let shift = (origin.0 % f, origin.1 % f);
        let window = aperture.place(f, shift, origin);
        // the window's cell 0 is the whole output's cell origin / f
        let (cx, cy) = ((origin.0 / f) as f32, (origin.1 / f) as f32);
        assert!((window.x0 - (whole.x0 + cx * whole.step)).abs() < 1e-4);
        assert!((window.y0 - (whole.y0 + cy * whole.step)).abs() < 1e-4);
        // the frame's centre is the middle of the cells, its corners about a half diagonal away
        let mid = whole.x0 + (480 / f) as f32 * whole.step - whole.step / 2.0;
        assert!(mid.abs() < 1e-4, "{mid}");
        let corner = (whole.x0.hypot(whole.y0) - 1.0).abs();
        assert!(corner < 0.01, "{corner}");
    }

    /// Every bokeh blurs a photo, keeps a point's energy and the focus sharp, and renders
    /// differently from the disc.
    #[test]
    fn every_bokeh_blurs_and_keeps_the_focus_sharp() {
        let (w, h) = (200, 160);
        let mut s = on(100.0);
        s.masks.push(centre_mask(2, 0.1));
        s.lens_blur.focus_mask = Some(2);
        let mut img = scene(w, h, 30, 30);
        img.set(170, 130, [50.0; 3]);
        let render = |s: &DevelopSettings| {
            let mut out = img.clone();
            apply(&mut out, s, &frame(s, w, h), w as f64, None);
            out
        };
        let circle = render(&s);
        let energy = |i: &Rgb32f| i.data.iter().map(|c| c[1]).sum::<f32>();
        for b in Bokeh::ALL.into_iter().skip(1) {
            s.lens_blur.bokeh = b;
            let out = render(&s);
            assert_eq!(out.get(100, 80), img.get(100, 80), "{b:?}: the focus stays sharp");
            assert!(out.data != circle.data, "{b:?} renders as the disc");
            assert!((energy(&out) - energy(&img)).abs() / energy(&img) < 0.15, "{b:?}: {} → {}", energy(&img), energy(&out));
            assert!(out.data.iter().flatten().all(|v| v.is_finite()), "{b:?}");
        }
    }

    /// Hostile settings and images: no panic, no NaN.
    #[test]
    fn hostile_input_never_panics() {
        for (amount, bokeh) in [f64::NAN, f64::INFINITY, -5.0, 1e9].into_iter().flat_map(|a| Bokeh::ALL.map(|b| (a, b))) {
            let mut s = on(amount);
            s.lens_blur.boost = f64::NAN;
            s.lens_blur.focus_mask = Some(99);
            s.lens_blur.bokeh = bokeh;
            for (w, h) in [(1, 1), (1, 7), (9, 1), (33, 5)] {
                let mut img = Rgb32f::filled(w, h, [0.5, f32::NAN, f32::INFINITY]);
                apply(&mut img, &s, &frame(&s, w, h), 1e6, None);
                let mut img = Rgb32f::filled(w, h, [0.5; 3]);
                apply(&mut img, &s, &frame(&s, w, h), w.max(h) as f64, None);
                assert!(img.data.iter().flatten().all(|v| v.is_finite()), "{amount} {bokeh:?} {w}×{h}");
            }
        }
        // a mismatched buffer is left alone
        let s = on(50.0);
        let mut img = Rgb32f { width: 10, height: 10, data: vec![[0.5; 3]; 7] };
        apply(&mut img, &s, &frame(&s, 10, 10), 10.0, None);
        assert_eq!(img.data.len(), 7);
    }

    /// A stored depth map `w × h`: from 0 (far) on the left to 255 (near) on the right.
    fn ramp_map(w: usize, h: usize) -> lightcraft_develop::DepthMap {
        let data: Vec<u8> = (0..w * h).map(|i| ((i % w) * 255 / (w - 1)) as u8).collect();
        lightcraft_develop::DepthMap::from_bytes(w, h, &data).unwrap()
    }

    /// Focusing by a stored depth map at `focal` with `range`.
    fn by_depth_at(focal: f64, range: f64, map: lightcraft_develop::DepthMap) -> DevelopSettings {
        let mut s = on(60.0);
        s.lens_blur.depth = true;
        s.lens_blur.depth_map = Some(map);
        (s.lens_blur.focal_distance, s.lens_blur.focal_range) = (focal, range);
        s
    }

    /// Focusing by depth (#4328's rule): what lies within the focal range is in focus and the blur
    /// grows linearly with the depth beyond it, in front and behind.
    #[test]
    fn a_stored_depth_map_sets_the_focus() {
        let (w, h) = (101, 8);
        let s = by_depth_at(70.0, 20.0, ramp_map(w, h));
        let img = Rgb32f::from_fn(w, h, |_, _| [0.2; 3]);
        let f = focus(&img, &s, &frame(&s, w, h), None);
        let at = |x: usize| f.data[3 * w + x];
        assert!(at(70) > 0.99 && at(62) > 0.99 && at(78) > 0.99, "within the range: {} {} {}", at(62), at(70), at(78));
        assert!(at(95) < at(85) && at(85) < 1.0, "nearer than the range: blurred more the nearer");
        assert!(at(40) < at(55) && at(55) < 1.0, "farther: blurred more the farther");
        assert!(at(5) < 0.01, "0.55 beyond the range: fully blurred, {}", at(5));
        // linear, not a smooth step: halfway through the spread is half the focus
        let x = ((0.8 + DEPTH_SPREAD / 2.0) * 100.0).round() as usize;
        assert!((at(x) - 0.5).abs() < 0.05, "{}", at(x));
    }

    /// The focus mask's selection takes one focus, its own: in focus when the focal plane is on it,
    /// uniformly blurred when it isn't, its edge the mask's.
    #[test]
    fn the_focus_mask_gives_the_subject_one_focus() {
        let (w, h) = (90, 90);
        let img = Rgb32f::from_fn(w, h, |_, _| [0.2; 3]);
        let inside = |x: usize, y: usize| (x as f64 - 45.0).hypot(y as f64 - 45.0) < 12.0;
        for (focal, sharp) in [(50.0, true), (5.0, false)] {
            let mut s = by_depth_at(focal, 0.0, ramp_map(w, h));
            s.masks.push(centre_mask(1, 0.2));
            s.lens_blur.focus_mask = Some(1);
            let f = focus(&img, &s, &frame(&s, w, h), None);
            let sub: Vec<f32> = (0..w * h).filter(|i| inside(i % w, i / w)).map(|i| f.data[i]).collect();
            if sharp {
                assert!(sub.iter().all(|v| *v > 0.95), "the whole subject is sharp, not only its middle depth");
            } else {
                assert!(sub.iter().all(|v| (v - sub[0]).abs() < 0.02), "uniform over the subject");
                assert!(sub[0] < 0.5);
            }
        }
    }

    /// Without a map, with focusing by depth off, or with a damaged map, the focus is as before;
    /// Transition only applies without depth.
    #[test]
    fn without_a_usable_depth_map_the_focus_is_as_before() {
        let (w, h) = (64, 48);
        let img = scene(w, h, 50, 10);
        let fr = frame(&on(60.0), w, h);
        let plain = focus(&img, &on(60.0), &fr, None).data;
        let mut s = by_depth_at(70.0, 20.0, ramp_map(w, h));
        assert!(by_depth(&s));
        assert!(subject_estimate(&img, &s, None).is_none(), "no estimate needed");
        s.lens_blur.depth = false;
        assert!(!by_depth(&s));
        assert_eq!(focus(&img, &s, &fr, None).data, plain);
        s.lens_blur.depth = true;
        s.lens_blur.depth_map.as_mut().unwrap().data = "damaged!".into();
        assert_eq!(focus(&img, &s, &fr, None).data, plain);
        s.lens_blur.depth_map = None;
        assert!(!by_depth(&s));
        assert_eq!(focus(&img, &s, &fr, None).data, plain);
    }

    /// The blur follows the depth, from a map coarser than the photo too (guided upsampling):
    /// focused near (the right), the right keeps its detail and the far left loses it; focused
    /// far, the other way round.
    #[test]
    fn the_blur_follows_the_depth() {
        let (w, h) = (120, 40);
        let img = Rgb32f::from_fn(w, h, |x, y| if (x + y) % 2 == 0 { [0.8; 3] } else { [0.05; 3] });
        for map in [ramp_map(w, h), ramp_map(30, 10)] {
            for (focal, near_sharp) in [(100.0, true), (0.0, false)] {
                let s = by_depth_at(focal, 10.0, map.clone());
                let mut out = img.clone();
                apply(&mut out, &s, &frame(&s, w, h), w as f64, None);
                let contrast = |x0: usize, x1: usize| {
                    let v: Vec<f32> = (x0..x1).map(|x| out.get(x, 20)[0]).collect();
                    v.iter().cloned().fold(f32::MIN, f32::max) - v.iter().cloned().fold(f32::MAX, f32::min)
                };
                let (near, far) = (contrast(110, 118), contrast(2, 10));
                if near_sharp {
                    assert!(near > 0.7 && far < 0.2, "focused near: {near} {far}");
                } else {
                    assert!(far > 0.7 && near < 0.2, "focused far: {near} {far}");
                }
            }
        }
    }

    /// Clicking the photo reads the stored depth there: 0 at the far left, 1 at the near right.
    #[test]
    fn depth_at_reads_the_point() {
        let mut s = DevelopSettings::default();
        assert_eq!(depth_at(&s, Point::new(0.5, 0.5)), None);
        s.lens_blur.depth_map = Some(ramp_map(200, 100));
        let at = |x: f64| depth_at(&s, Point::new(x, 0.5)).unwrap();
        assert!(at(0.0) < 0.01 && at(1.0) > 0.99 && (at(0.5) - 0.5).abs() < 0.01, "{} {} {}", at(0.0), at(0.5), at(1.0));
        assert_eq!(at(-3.0), at(0.0), "clamped to the photo");
        assert!(depth_at(&s, Point::new(f64::NAN, 0.5)).is_none());
    }

    /// Hostile depth maps and focus values: no panic, no NaN, and a map that doesn't decode is no
    /// depth.
    #[test]
    fn hostile_depth_maps_never_panic() {
        let one = lightcraft_develop::DepthMap::from_bytes(1, 1, &[255]).unwrap();
        let liar = lightcraft_develop::DepthMap { width: 1024, height: 1024, ..ramp_map(8, 8) };
        let huge = lightcraft_develop::DepthMap { width: u32::MAX, height: u32::MAX, ..ramp_map(8, 8) };
        for map in [one, liar.clone(), huge.clone(), ramp_map(8, 8)] {
            for (focal, range) in [(f64::NAN, f64::INFINITY), (-5.0, 1e9), (50.0, -1.0)] {
                let s = by_depth_at(focal, range, map.clone());
                for (w, h) in [(1, 1), (1, 7), (9, 1), (33, 5)] {
                    let mut img = Rgb32f::filled(w, h, [0.5, f32::NAN, f32::INFINITY]);
                    apply(&mut img, &s, &frame(&s, w, h), 1e6, None);
                    let mut img = Rgb32f::filled(w, h, [0.5; 3]);
                    apply(&mut img, &s, &frame(&s, w, h), w.max(h) as f64, None);
                    assert!(img.data.iter().flatten().all(|v| v.is_finite()), "{w}×{h}");
                }
            }
        }
        let mut s = DevelopSettings::default();
        for map in [liar, huge] {
            s.lens_blur.depth_map = Some(map);
            assert_eq!(depth_at(&s, Point::new(0.5, 0.5)), None);
        }
    }

    /// A damaged map is no depth there either: the whole-photo subject estimate is made as without
    /// a map, so a zoomed view keeps the focus of the whole render.
    #[test]
    fn a_damaged_depth_map_keeps_the_subject_estimate() {
        let (w, h) = (64, 48);
        let img = scene(w, h, 50, 10);
        let mut s = by_depth_at(70.0, 20.0, ramp_map(w, h));
        s.lens_blur.depth_map.as_mut().unwrap().data = "damaged!".into();
        assert!(!by_depth(&s));
        assert!(subject_estimate(&img, &s, None).is_some());
    }

    /// The map is on the photo before lens corrections and Upright, as `focusAt` reads it: under a
    /// warp that moves pixels, each output pixel takes the depth of the photo point it shows.
    #[test]
    fn the_depth_stays_on_the_photo_under_a_warp() {
        let (w, h) = (90, 60);
        let mut s = by_depth_at(50.0, 0.0, ramp_map(w, h));
        s.geometry.vertical = 40.0;
        s.optics.distortion = 60.0;
        let fr = frame(&s, w, h);
        let on_photo = fr.for_mask(true);
        assert!(on_photo.mask_warp().is_some(), "the warp moves pixels");
        // (unguided: a guide of another size)
        let plane = DepthGrid::of(&s).unwrap().plane(&fr, w, h, &Plane::new(0, 0));
        let m = on_photo.out_to_mask(w, h);
        for (x, y) in [(5, 5), (80, 10), (45, 30), (10, 55), (85, 50)] {
            let want = depth_at(&s, m.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5))).unwrap() as f32;
            let got = plane.data[y * w + x];
            assert!((got - want).abs() < 1e-3, "({x}, {y}): {got} vs the photo's {want}");
        }
    }

    /// Focus by Depth's first focal distance is the depth the render shows where the subject is,
    /// under a warp that moves pixels too.
    #[test]
    fn the_subject_depth_is_read_on_the_photo_under_a_warp() {
        use crate::masks::{MatteKind, Mattes};
        let (w, h) = (300, 200);
        let mut s = by_depth_at(0.0, 0.0, ramp_map(w, h));
        s.geometry.vertical = 40.0;
        s.optics.distortion = 60.0;
        s.geometry.offset_x = 40.0;
        let src = Rgb32f::filled(w, h, [0.2; 3]);
        let mut person = lightcraft_raster::Image::<u8>::new(w, h);
        for y in 10..60 {
            for x in 220..290 {
                person.set(x, y, 255);
            }
        }
        let mut mattes = Mattes::default();
        mattes.push(MatteKind::Person, person);
        let fr = frame(&s, w, h);
        let plane = DepthGrid::of(&s).unwrap().plane(&fr, w, h, &Plane::new(0, 0));
        let o = fr.norm_to_out(w, h).apply(subject_point(&src, &s, Some(&mattes)).unwrap());
        let shown = plane.data[(o.y as usize).min(h - 1) * w + (o.x as usize).min(w - 1)];
        let read = depth_at(&s, subject_photo_point(&src, &s, Some(&mattes)).unwrap()).unwrap() as f32;
        assert!((shown - read).abs() < 0.01, "rendered {shown} vs read {read}");
    }

    /// Under a warp that moves pixels, the subject's point on the photo (where Find Subject's
    /// Object mask is clicked) is on the person, where the point on the warped image is not.
    #[test]
    fn the_subject_photo_point_is_on_the_person_under_a_warp() {
        use crate::masks::{MatteKind, Mattes};
        let (w, h) = (300, 200);
        let mut s = DevelopSettings::default();
        s.geometry.vertical = 40.0;
        s.optics.distortion = 60.0;
        s.geometry.offset_x = 40.0;
        let src = Rgb32f::filled(w, h, [0.2; 3]);
        let mut person = lightcraft_raster::Image::<u8>::new(w, h);
        for y in 20..40 {
            for x in 230..260 {
                person.set(x, y, 255);
            }
        }
        let mut mattes = Mattes::default();
        mattes.push(MatteKind::Person, person);
        let on_person = |p: Point| (230.0 / 300.0..260.0 / 300.0).contains(&p.x) && (20.0 / 200.0..40.0 / 200.0).contains(&p.y);
        let warped = subject_point(&src, &s, Some(&mattes)).unwrap();
        assert!(!on_person(warped), "the warp should move the point: {warped:?}");
        let p = subject_photo_point(&src, &s, Some(&mattes)).unwrap();
        assert!(on_person(p), "{p:?}");
    }
}
