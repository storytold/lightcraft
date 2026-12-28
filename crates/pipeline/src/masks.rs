//! Mask evaluation: each mask becomes an alpha plane at output resolution.
//!
//! Shapes are defined in normalized oriented-image coordinates; sizes are in "long-edge units".
//! Components combine with Add (max), Subtract (a·(1−c)) and Intersect (a·c).
//!
//! AI shapes (Sky, Subject, Background, People) use the segmentation [`Mattes`] the source carries
//! (DNG semantic masks, e.g. iPhone ProRAW's) when it has a matching one, else a heuristic.

use lightcraft_develop::{BrushStroke, DevelopSettings, LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape, SegMask};
use lightcraft_geom::{Orientation, Point};
use lightcraft_raster::{Image, Plane, Rgb32f};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use crate::for_rows;
use crate::geometry::Frame;

/// What an embedded segmentation matte selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatteKind {
    Sky,
    /// A whole person (all people in the photo).
    Person,
    Skin,
    Hair,
    Teeth,
    Glasses,
}

impl MatteKind {
    /// A stable code for serialization (e.g. a smart preview's stored mattes); never renumber.
    pub fn code(self) -> u8 {
        match self {
            MatteKind::Sky => 0,
            MatteKind::Person => 1,
            MatteKind::Skin => 2,
            MatteKind::Hair => 3,
            MatteKind::Teeth => 4,
            MatteKind::Glasses => 5,
        }
    }

    /// [`MatteKind::code`]'s inverse (`None` for a code this build doesn't know).
    pub fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(MatteKind::Sky),
            1 => Some(MatteKind::Person),
            2 => Some(MatteKind::Skin),
            3 => Some(MatteKind::Hair),
            4 => Some(MatteKind::Teeth),
            5 => Some(MatteKind::Glasses),
            _ => None,
        }
    }
}

/// Segmentation mattes that came with the source: 0..255 alpha planes, each covering the whole
/// (EXIF-oriented) source image at its own resolution. Several mattes of one kind (e.g. one per
/// person) are combined with max. A render may add the photo's depth map ([`with_depth`]).
#[derive(Clone, Default)]
pub struct Mattes {
    // (shared planes: a copy with a depth map added is cheap)
    mattes: Vec<(MatteKind, Arc<Image<u8>>)>,
    /// Depth in 0..1 over the same frame as the mattes. Smart previews store only segmentation mattes.
    depth: Option<Arc<Plane>>,
    source: Option<Weak<Mattes>>,
}

impl PartialEq for Mattes {
    fn eq(&self, other: &Self) -> bool {
        self.mattes == other.mattes && self.depth == other.depth
    }
}

impl std::fmt::Debug for Mattes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.mattes.iter().map(|(k, m)| (k, m.width, m.height))).finish()
    }
}

impl Mattes {
    /// Add a matte (empty ones are ignored).
    pub fn push(&mut self, kind: MatteKind, matte: Image<u8>) {
        if matte.width > 0 && matte.height > 0 && matte.data.len() == matte.width * matte.height {
            self.mattes.push((kind, Arc::new(matte)));
            self.source = None;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.mattes.is_empty() && self.depth.is_none()
    }

    /// Memory held (bytes).
    pub fn bytes(&self) -> usize {
        self.mattes.iter().map(|(_, m)| m.data.len()).sum::<usize>() + self.depth.as_ref().map_or(0, |d| std::mem::size_of_val(d.data.as_slice()))
    }

    /// The photo's depth map, when [`with_depth`] added it.
    pub fn depth(&self) -> Option<&Plane> {
        self.depth.as_deref()
    }

    /// The stored mattes, in insertion order (kind and plane), e.g. for storing them with a
    /// photo's proxy source.
    pub fn iter(&self) -> impl Iterator<Item = (MatteKind, &Image<u8>)> {
        self.mattes.iter().map(|(k, m)| (*k, m.as_ref()))
    }

    fn of(&self, kinds: &[MatteKind]) -> Vec<&Image<u8>> {
        self.mattes.iter().filter(|(k, _)| kinds.contains(k)).map(|(_, m)| m.as_ref()).collect()
    }

    /// Whether a mask of the photo's Subject comes from these mattes (a person, or a person's
    /// parts) rather than from the saliency heuristic.
    pub fn selects_subject(&self) -> bool {
        !self.for_shape(&MaskShape::Subject).is_empty()
    }

    /// The mattes a shape uses instead of its heuristic (empty: none fits).
    fn for_shape(&self, shape: &MaskShape) -> Vec<&Image<u8>> {
        use MatteKind::*;
        // the whole person: a person matte, else the union of the parts
        let person = || {
            let p = self.of(&[Person]);
            if p.is_empty() { self.of(&[Skin, Hair, Teeth, Glasses]) } else { p }
        };
        match shape {
            MaskShape::Sky => self.of(&[Sky]),
            MaskShape::Subject => person(),
            MaskShape::People { parts, .. } => {
                let wanted: Vec<MatteKind> = parts
                    .iter()
                    .filter_map(|p| {
                        let p = p.to_ascii_lowercase();
                        [("skin", Skin), ("hair", Hair), ("teeth", Teeth), ("glasses", Glasses)]
                            .into_iter()
                            .find(|(n, _)| p.contains(n))
                            .map(|(_, k)| k)
                    })
                    .collect();
                let whole =
                    parts.is_empty() || parts.iter().any(|p| matches!(p.to_ascii_lowercase().as_str(), "person" | "entire person" | "entireperson"));
                // parts without a matte (lips, clothes, …) keep the heuristic
                if whole { person() } else { self.of(&wanted) }
            }
            _ => Vec::new(),
        }
    }
}

/// One decoded depth grid, independent of any source's segmentation planes.
struct DecodedDepth {
    side: u32,
    data: Arc<str>,
    plane: Arc<Plane>,
}

static DEPTH_MEMO: Mutex<Vec<DecodedDepth>> = Mutex::new(Vec::new());

fn selects_by_depth(m: &Mask) -> bool {
    m.components.iter().any(|c| matches!(c.shape, MaskShape::DepthRange { .. }))
}

/// The mattes a render of `s` evaluates its masks against: the source's `mattes`, with the photo's depth map
/// ([`DevelopSettings::depth_map`]) added when a mask selects by depth and the map is sound.
///
/// The alpha cache identifies the source and the decoded grid separately.
pub fn with_depth(mattes: Option<&Arc<Mattes>>, s: &DevelopSettings) -> Option<Arc<Mattes>> {
    let Some(map) = s.depth_map.as_ref().filter(|m| m.rect.is_none() && s.masks.iter().any(selects_by_depth)) else {
        return mattes.cloned();
    };
    let mut memo = DEPTH_MEMO.lock().unwrap_or_else(PoisonError::into_inner);
    let depth = if let Some(e) = memo.iter().find(|e| e.side == map.side && e.data == map.data) {
        e.plane.clone()
    } else {
        let Some(data) = map.depth() else { return mattes.cloned() };
        let side = map.side as usize;
        let plane = Arc::new(Image { width: side, height: side, data });
        if memo.len() >= 4 {
            memo.remove(0);
        }
        memo.push(DecodedDepth { side: map.side, data: map.data.clone(), plane: plane.clone() });
        plane
    };
    let mut out = mattes.map_or_else(Mattes::default, |m| (**m).clone());
    out.source = mattes.map(Arc::downgrade);
    out.depth = Some(depth);
    Some(Arc::new(out))
}

pub struct Evaluated {
    /// The mask's id ([`Mask::id`]).
    pub id: u32,
    /// Shared with the [`AlphaCache`] that keeps it for the next render.
    pub alpha: Arc<Plane>,
    pub adjust: LocalAdjustments,
}

#[inline]
fn smooth(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Most bytes of alpha planes a render keeps at once: every evaluated mask retains a full-size `f32` plane, so a
/// sidecar listing thousands of masks must not multiply the output size. Only the first mask is kept regardless of
/// the budget (one plane is the least a mask render can use), so the retained planes never exceed
/// `max(budget, one plane)`.
// u64: the byte counts do not fit a 32-bit usize for large frames
const MAX_ALPHA_BYTES: u64 = 2 << 30;

/// How many masks a full-size `w` × `h` picture has room for: [`max_masks`] of a photo of that size, until an output
/// larger than the photo tightens it.
pub fn cap_for(w: usize, h: usize) -> usize {
    let plane = (w as u64).saturating_mul(h as u64).saturating_mul(4).max(1);
    usize::try_from(MAX_ALPHA_BYTES / plane).unwrap_or(usize::MAX).max(1)
}

/// How many visible, nonempty masks to evaluate, in order, for this output. The cap comes from
/// the uncropped original source size (so a downscaled preview, a preview-level source, or a zoom
/// window applies the same masks as a full-size export, #5527), and is tightened if an upscaled
/// output or window would exceed the alpha-plane byte bound.
pub fn max_masks(frame: &Frame, w: usize, h: usize) -> usize {
    let (sw, sh) =
        frame.native_size.filter(|&(nw, nh)| nw > 0 && nh > 0 && nw.max(nh) > frame.src_w.max(frame.src_h)).unwrap_or((frame.src_w, frame.src_h));
    let source = cap_for(sw, sh);
    let full = frame.view.map_or(source, |v| source.min(cap_for(v.full_w as usize, v.full_h as usize)));
    full.min(cap_for(w, h))
}

/// The visible masks with components that fit within [`max_masks`] for a `w` × `h` render of `frame`, in order.
pub fn evaluated<'a>(masks: &'a [Mask], frame: &Frame, w: usize, h: usize) -> impl Iterator<Item = &'a Mask> + use<'a> {
    evaluated_up_to(masks, max_masks(frame, w, h))
}

/// Select the same prefix without a frame: during window planning, before the window's frame exists, and to report
/// which masks a photo's renders apply (`limit`: [`cap_for`] its size).
pub fn evaluated_up_to(masks: &[Mask], limit: usize) -> impl Iterator<Item = &Mask> {
    renderable(masks).take(limit)
}

/// The masks [`evaluated_up_to`] leaves out only because `limit` others come before them (never a hidden or empty one).
pub fn past_limit(masks: &[Mask], limit: usize) -> impl Iterator<Item = &Mask> {
    renderable(masks).skip(limit)
}

fn renderable(masks: &[Mask]) -> impl Iterator<Item = &Mask> {
    masks.iter().filter(|m| m.visible && !m.components.is_empty())
}

/// The visible masks with components, evaluated in order (`mattes`: the source's, see [`Mattes`]).
#[allow(clippy::too_many_arguments)]
pub fn evaluate(masks: &[Mask], frame: &Frame, w: usize, h: usize, img: &Rgb32f, log_l: &Plane, ev: f32, mattes: Option<&Mattes>) -> Vec<Evaluated> {
    evaluated(masks, frame, w, h)
        .map(|m| Evaluated { id: m.id, alpha: Arc::new(evaluate_one(m, frame, w, h, img, log_l, ev, mattes)), adjust: m.adjust })
        .collect()
}

/// What a render's masks are evaluated against besides their own definitions: [`alpha_key`] keys
/// each alpha by the parts of it the mask reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AlphaKeys {
    /// The output frame and size (`Plan::geo`): every mask depends on it.
    pub geo: u64,
    /// The image the masks see, before exposure (`Plan::lin_key`): range masks, the Sky / Subject
    /// / Background heuristics, Auto Mask brushes and Refine Edges read it.
    pub image: u64,
}

/// Alpha planes (`P`: a CPU [`Plane`], or a renderer's device buffer) of the last render's visible
/// masks, keyed by [`alpha_key`]. A slider drag that changes nothing a mask reads (Exposure for
/// gradients and brushes, Clarity, the mask's own sliders except Amount) reuses its alpha instead
/// of evaluating it again. Holds only the masks of the last render (one plane per visible mask),
/// tied to the segmentation mattes they were evaluated with.
pub struct AlphaCache<P = Plane> {
    /// Identifies the mattes without keeping them alive (they belong to the photo's source, whose
    /// owner counts their bytes and frees them with it).
    mattes: Option<Weak<Mattes>>,
    depth: Option<Weak<Plane>>,
    slots: Vec<(u64, Arc<P>)>,
}

impl<P> Clone for AlphaCache<P> {
    fn clone(&self) -> Self {
        AlphaCache { mattes: self.mattes.clone(), depth: self.depth.clone(), slots: self.slots.clone() }
    }
}

impl<P> Default for AlphaCache<P> {
    fn default() -> Self {
        AlphaCache { mattes: None, depth: None, slots: Vec::new() }
    }
}

impl<P> AlphaCache<P> {
    /// The alphas held for a render with `mattes` (none when the mattes changed), taken out of
    /// the cache: hand back the ones the render used with [`Self::keep`].
    pub fn take(&mut self, mattes: Option<&Arc<Mattes>>) -> Vec<(u64, Arc<P>)> {
        let (source, depth) = matte_identity(mattes);
        let same_source = same_weak(self.mattes.take(), source);
        let same_depth = same_weak(self.depth.take(), depth);
        let slots = std::mem::take(&mut self.slots);
        if same_source && same_depth { slots } else { Vec::new() }
    }

    /// Hold `slots` (the alphas a render with `mattes` used), dropping everything else.
    pub fn keep(&mut self, mattes: Option<&Arc<Mattes>>, slots: Vec<(u64, Arc<P>)>) {
        (self.mattes, self.depth) = matte_identity(mattes);
        self.slots = slots;
    }

    /// The alphas held.
    pub fn planes(&self) -> impl Iterator<Item = &Arc<P>> {
        self.slots.iter().map(|(_, p)| p)
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}

fn matte_identity(mattes: Option<&Arc<Mattes>>) -> (Option<Weak<Mattes>>, Option<Weak<Plane>>) {
    let Some(m) = mattes else { return (None, None) };
    let source = m.source.clone().or_else(|| (m.depth.is_none() || !m.mattes.is_empty()).then(|| Arc::downgrade(m)));
    (source, m.depth.as_ref().map(Arc::downgrade))
}

fn same_weak<T>(a: Option<Weak<T>>, b: Option<Weak<T>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.ptr_eq(&b),
        _ => false,
    }
}

/// Whether the alpha of mask `m` reads the image (`.0`) and the global exposure (`.1`), beyond
/// its own definition and the frame. Errs towards yes: a mask said to read something it doesn't
/// is only evaluated more often than it needs to be.
fn reads(m: &Mask) -> (bool, bool) {
    let (mut image, mut exposure) = (m.refine > 0.0, false);
    for c in &m.components {
        let (i, e) = match &c.shape {
            MaskShape::Linear { .. } | MaskShape::Radial { .. } | MaskShape::Landscape { .. } => (false, false),
            // the depth map's edges are snapped to the photo's where it is coarser than the output
            MaskShape::DepthRange { .. } => (true, false),
            // a stored segmentation is guided-filtered by the photo's log luminance (`sample_seg`,
            // #3272); an Object with clicks but no segmentation uses the heuristic
            MaskShape::Prompt { seg, detail, .. } => (seg.is_some() || !detail.is_empty(), false),
            MaskShape::Object { hint, seg, detail, .. } => (!hint.is_empty() || seg.is_some() || !detail.is_empty(), false),
            MaskShape::Brush { strokes } => (strokes.iter().any(|s| s.auto_mask), false),
            // (with a source matte these read neither: counted as if they did)
            MaskShape::LuminanceRange { .. } | MaskShape::ColorRange { .. } | MaskShape::Sky => (true, true),
            MaskShape::Subject | MaskShape::Background | MaskShape::People { .. } => (true, false),
        };
        image |= i;
        exposure |= e;
    }
    (image, exposure)
}

/// Hashes a float by its bits (distinct values, signed zeros and NaN payloads hash apart).
fn hash_f64(v: f64, h: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    v.to_bits().hash(h);
}

fn hash_points(points: &[Point], h: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    points.len().hash(h);
    for p in points {
        let Point { x, y } = *p;
        hash_f64(x, h);
        hash_f64(y, h);
    }
}

/// Hashes a stored segmentation: its grid size, bytes (as bytes, not through `Debug`), covered
/// rectangle and snapshot reference.
fn hash_seg(s: &SegMask, h: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    let SegMask { side, data, rect, grid } = s;
    side.hash(h);
    data.hash(h);
    rect.is_some().hash(h);
    for v in rect.iter().flatten() {
        hash_f64(*v, h);
    }
    grid.hash(h);
}

fn hash_segs(seg: &Option<SegMask>, detail: &[SegMask], h: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    seg.is_some().hash(h);
    if let Some(s) = seg {
        hash_seg(s, h);
    }
    detail.len().hash(h);
    for d in detail {
        hash_seg(d, h);
    }
}

/// Hashes everything of a brush stroke.
fn hash_stroke(s: &BrushStroke, h: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    let BrushStroke { points, size, feather, flow, density, erase, auto_mask, pressure } = s;
    hash_points(points, h);
    for v in [size, feather, flow, density] {
        hash_f64(*v, h);
    }
    (erase, auto_mask).hash(h);
    pressure.len().hash(h);
    for p in pressure {
        p.to_bits().hash(h);
    }
}

/// Keys of what a brush has painted as its strokes are applied: element `i` is the key of the
/// first `i` strokes (`strokes.len() + 1` in all). Valid for one source and [`AlphaKeys::geo`], and
/// for strokes without Auto Mask (those read the image).
pub fn brush_keys(strokes: &[BrushStroke], on_photo: bool) -> Vec<u64> {
    use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher, Hash, Hasher};
    let mut h = BuildHasherDefault::<DefaultHasher>::default().build_hasher();
    on_photo.hash(&mut h);
    let mut keys = vec![h.finish()];
    keys.extend(strokes.iter().map(|s| {
        hash_stroke(s, &mut h);
        h.finish()
    }));
    keys
}

/// Hashes everything of a shape (every field of every variant: a new one fails to compile here
/// until it is decided whether the alpha reads it).
fn hash_shape(shape: &MaskShape, h: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    std::mem::discriminant(shape).hash(h);
    match shape {
        MaskShape::Brush { strokes } => {
            strokes.len().hash(h);
            for s in strokes {
                hash_stroke(s, h);
            }
        }
        MaskShape::Linear { start, end } => hash_points(&[*start, *end], h),
        MaskShape::Radial { center, rx, ry, angle, feather, invert } => {
            hash_points(&[*center], h);
            for v in [rx, ry, angle, feather] {
                hash_f64(*v, h);
            }
            invert.hash(h);
        }
        MaskShape::ColorRange { samples, refine } => {
            samples.len().hash(h);
            for v in samples.iter().flatten() {
                hash_f64(*v, h);
            }
            hash_f64(*refine, h);
        }
        MaskShape::LuminanceRange { lo, hi, lo_feather, hi_feather } => {
            for v in [lo, hi, lo_feather, hi_feather] {
                hash_f64(*v, h);
            }
        }
        MaskShape::DepthRange { lo, hi, feather } => {
            for v in [lo, hi, feather] {
                hash_f64(*v, h);
            }
        }
        MaskShape::Subject | MaskShape::Sky | MaskShape::Background => {}
        MaskShape::Object { hint, exclude, seg, detail, edge } => {
            hash_points(hint, h);
            hash_points(exclude, h);
            hash_segs(seg, detail, h);
            hash_f64(*edge, h);
        }
        MaskShape::Prompt { text, seg, detail, edge } => {
            text.hash(h);
            hash_segs(seg, detail, h);
            hash_f64(*edge, h);
        }
        MaskShape::People { person, parts } => {
            person.hash(h);
            parts.hash(h);
        }
        MaskShape::Landscape { class } => class.hash(h),
    }
}

/// The key of mask `m`'s alpha in a render with `keys` and global exposure `ev`: everything
/// [`evaluate_one`] reads — its components, Refine Edges, Invert and Amount, the frame its
/// coordinates are on ([`Mask::on_photo`]: on the photo before the warp, or an old mask's corrected
/// frame), the render's frame, and the image and exposure for the masks that read them ([`reads`]).
/// Not its other sliders, its components' names, its name or id. The definition is hashed
/// field by field (floats by their bits, a stored segmentation's text as bytes), not through
/// `Debug`, so the cost of a key does not grow with formatting the strokes and grids.
pub fn alpha_key(m: &Mask, keys: AlphaKeys, ev: f32) -> u64 {
    use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher, Hash, Hasher};
    // (a field added to `Mask` or `MaskComponent` fails to compile here until it is decided
    // whether the alpha reads it)
    let Mask { id: _, name: _, visible: _, invert, components, adjust, refine, on_photo, disabled_sections: _, point_colors: _ } = m;
    let (image, exposure) = reads(m);
    let mut h = BuildHasherDefault::<DefaultHasher>::default().build_hasher();
    keys.geo.hash(&mut h);
    image.then_some(keys.image).hash(&mut h);
    exposure.then_some(ev.to_bits()).hash(&mut h);
    (refine.to_bits(), invert, adjust.amount.to_bits(), on_photo).hash(&mut h);
    // each component's op, invert and shape, as `evaluate_one` reads them (not its name)
    components.len().hash(&mut h);
    for c in components {
        let MaskComponent { name: _, op, invert, shape } = c;
        (std::mem::discriminant(op), invert).hash(&mut h);
        hash_shape(shape, &mut h);
    }
    h.finish()
}

/// [`evaluate`], reusing the alphas `cache` holds for masks whose inputs are unchanged and keeping
/// this render's there. The result is identical to [`evaluate`]'s.
pub(crate) fn evaluate_cached(
    masks: &[Mask],
    frame: &Frame,
    (img, log_l): (&Rgb32f, &Plane),
    ev: f32,
    mattes: Option<&Arc<Mattes>>,
    keys: AlphaKeys,
    cache: &mut AlphaCache,
) -> Vec<Evaluated> {
    let (w, h) = (img.width, img.height);
    let old = cache.take(mattes);
    let mut used = Vec::new();
    // (the same first `max_masks` as `evaluate`: the cache holds no more planes than a render keeps)
    let out = evaluated(masks, frame, w, h)
        .map(|m| {
            let key = alpha_key(m, keys, ev);
            let alpha = match old.iter().find(|(k, _)| *k == key) {
                Some((_, a)) => a.clone(),
                None => Arc::new(evaluate_one(m, frame, w, h, img, log_l, ev, mattes.map(Arc::as_ref))),
            };
            used.push((key, alpha.clone()));
            Evaluated { id: m.id, alpha, adjust: m.adjust }
        })
        .collect();
    cache.keep(mattes, used);
    out
}

/// `f(a, b)` for each value `a` of `p` and the value `b` at the same index of `q`, row-parallel.
fn zip_rows(p: &mut Plane, q: &Plane, f: impl Fn(&mut f32, f32) + Sync + Send) {
    let w = p.width;
    for_rows(&mut p.data, w, |y, row| {
        let Some(src) = q.data.get(y * w..y * w + row.len()) else { return };
        for (a, b) in row.iter_mut().zip(src) {
            f(a, *b);
        }
    });
}

/// `f` on each value of `p`, row-parallel.
fn map_rows(p: &mut Plane, f: impl Fn(&mut f32) + Sync + Send) {
    let w = p.width;
    for_rows(&mut p.data, w, |_, row| row.iter_mut().for_each(&f));
}

/// The alpha plane of mask `m` (whether visible or not): its components combined, inverted and
/// scaled by its amount.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_one(m: &Mask, frame: &Frame, w: usize, h: usize, img: &Rgb32f, log_l: &Plane, ev: f32, mattes: Option<&Mattes>) -> Plane {
    evaluate_one_with(m, frame, w, h, Some((img, log_l)), ev, mattes).unwrap_or_else(|| Plane::new(w, h))
}

/// Evaluate a mask without an image guide, or return `None` if one is needed.
pub fn evaluate_one_without_guide(m: &Mask, frame: &Frame, w: usize, h: usize, ev: f32, mattes: Option<&Mattes>) -> Option<Plane> {
    if mask_needs_image(m, frame, w, mattes) {
        return None;
    }
    evaluate_one_with(m, frame, w, h, None, ev, mattes)
}

/// Whether `comp`'s alpha is inverted before it is combined; `first`: it is its mask's first component;
/// `has_depth`: the render has the photo's depth map ([`Mattes::depth`]).
///
/// Without a depth map a [`MaskShape::DepthRange`] is empty: nothing is known to be in range, and its
/// inverse must not select everything. An inverted one that adds to the selection (the first, or an added
/// one) is therefore left empty. One that is subtracted or intersected can only shrink the mask, so it keeps
/// its inversion.
pub fn component_inverts(comp: &MaskComponent, first: bool, has_depth: bool) -> bool {
    let adds = first || comp.op == MaskOp::Add;
    comp.invert && !(!has_depth && adds && matches!(comp.shape, MaskShape::DepthRange { .. }))
}

/// Evaluate the mask with an optional image guide. Returns `None` if the mask needs the guide.
pub(crate) fn evaluate_one_with(
    m: &Mask,
    frame: &Frame,
    w: usize,
    h: usize,
    guide: Option<(&Rgb32f, &Plane)>,
    ev: f32,
    mattes: Option<&Mattes>,
) -> Option<Plane> {
    // its coordinates on the photo before the warp, or (an old mask) on the corrected frame
    let frame = &*frame.for_mask(m.on_photo);
    let mut alpha = Plane::new(w, h);
    let mut first = true;
    let has_depth = mattes.is_some_and(|m| m.depth().is_some());
    for comp in &m.components {
        let mut c = shape_alpha_with(&comp.shape, frame, w, h, guide, ev, mattes)?;
        if component_inverts(comp, first, has_depth) {
            invert_component_alpha(&mut c, &comp.shape, frame, has_depth);
        }
        if first {
            alpha = c;
            first = false;
            continue;
        }
        match comp.op {
            MaskOp::Add => zip_rows(&mut alpha, &c, |a, c| *a = a.max(c)),
            MaskOp::Subtract => zip_rows(&mut alpha, &c, |a, c| *a *= 1.0 - c),
            MaskOp::Intersect => zip_rows(&mut alpha, &c, |a, c| *a *= c),
        }
        first = false;
    }
    if m.refine > 0.0 {
        let (_, log_l) = guide?;
        // Refine Edges: the mask's edges follow the photo's (window up to ~4 % of the long edge,
        // the width of a soft brush edge or gradient)
        let k = (m.refine / 100.0).clamp(0.0, 1.0) as f32;
        let sigma = (0.04 * frame.output_long(w, h) as f32 * k).max(1.0);
        let refined = guided_cross(log_l, &alpha, sigma, 0.02);
        let t = k.sqrt();
        zip_rows(&mut alpha, &refined, |a, r| *a += (r - *a) * t);
    }
    if m.invert {
        map_rows(&mut alpha, |v| *v = 1.0 - *v);
    }
    let amt = (m.adjust.amount / 100.0) as f32;
    if (amt - 1.0).abs() > 1e-6 {
        map_rows(&mut alpha, |v| *v *= amt);
    }
    Some(alpha)
}

/// Whether [`evaluate_one_with`] returns `None` for `m` without an image guide, for a `w` × `h`
/// render of `frame`. This mirrors the guide checks of [`shape_alpha_with`], [`sample_seg`] and
/// [`rasterize_brush`] without evaluating anything.
pub(crate) fn mask_needs_image(m: &Mask, frame: &Frame, w: usize, mattes: Option<&Mattes>) -> bool {
    let frame = &*frame.for_mask(m.on_photo);
    m.refine > 0.0 || m.components.iter().any(|c| shape_needs_image(&c.shape, frame, w, mattes))
}

/// Whether [`shape_alpha_with`] returns `None` for `shape` without an image guide.
pub(crate) fn shape_needs_image(shape: &MaskShape, frame: &Frame, w: usize, mattes: Option<&Mattes>) -> bool {
    if mattes.is_some_and(|m| !m.for_shape(shape).is_empty()) {
        return false;
    }
    match shape {
        MaskShape::Linear { .. } | MaskShape::Radial { .. } | MaskShape::Landscape { .. } => false,
        MaskShape::DepthRange { lo, hi, .. } => {
            lo.is_finite() && hi.is_finite() && mattes.and_then(Mattes::depth).is_some_and(|d| depth_cell_px(d, frame, w) >= 1.0)
        }
        MaskShape::Brush { strokes } => strokes.iter().any(|s| s.auto_mask),
        MaskShape::LuminanceRange { .. } | MaskShape::ColorRange { .. } | MaskShape::Sky => true,
        MaskShape::Object { seg, detail, .. } | MaskShape::Prompt { seg, detail, .. } if seg.is_some() || !detail.is_empty() => {
            // `sample_seg` follows the photo's edges where a grid cell is at least a pixel
            let coarse = seg.as_ref().and_then(SegGrid::new);
            let patches = detail.iter().take(lightcraft_develop::segmask::MAX_DETAIL).filter_map(SegGrid::new);
            let cell = coarse.iter().map(|g| g.cell_px(frame, w)).chain(patches.map(|g| g.cell_px(frame, w))).fold(0.0, f64::max);
            cell >= 1.0
        }
        MaskShape::Object { hint, .. } if hint.is_empty() => false,
        MaskShape::Prompt { .. } => false,
        MaskShape::Subject | MaskShape::Object { .. } | MaskShape::People { .. } => true,
        MaskShape::Background => shape_needs_image(&MaskShape::Subject, frame, w, mattes),
    }
}

/// Per-pixel positions in long-edge units for output pixel centres.
fn for_each_pos(frame: &Frame, w: usize, h: usize, out: &mut Plane, f: impl Fn(Point, usize) -> f32 + Sync + Send) {
    let m = frame.out_to_mask(w, h);
    let (ow, oh, l) = (frame.ow, frame.oh, frame.ow.max(frame.oh));
    for_rows(&mut out.data, w, |y, row| {
        for (x, v) in row.iter_mut().enumerate() {
            let n = m.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
            *v = f(Point::new(n.x * ow / l, n.y * oh / l), y * w + x);
        }
    });
}

/// The alpha plane of one component shape. AI shapes use the source's matching `mattes`, if any.
#[allow(clippy::too_many_arguments)]
pub fn shape_alpha(shape: &MaskShape, frame: &Frame, w: usize, h: usize, img: &Rgb32f, log_l: &Plane, ev: f32, mattes: Option<&Mattes>) -> Plane {
    shape_alpha_with(shape, frame, w, h, Some((img, log_l)), ev, mattes).unwrap_or_else(|| Plane::new(w, h))
}

/// Evaluate a component without an image guide, or return `None` if one is needed.
pub fn shape_alpha_without_guide(shape: &MaskShape, frame: &Frame, w: usize, h: usize, ev: f32, mattes: Option<&Mattes>) -> Option<Plane> {
    if shape_needs_image(shape, frame, w, mattes) {
        return None;
    }
    shape_alpha_with(shape, frame, w, h, None, ev, mattes)
}

/// Evaluate a component with an optional image guide. Stored mattes take precedence over heuristics.
pub(crate) fn shape_alpha_with(
    shape: &MaskShape,
    frame: &Frame,
    w: usize,
    h: usize,
    guide: Option<(&Rgb32f, &Plane)>,
    ev: f32,
    mattes: Option<&Mattes>,
) -> Option<Plane> {
    let fitting = mattes.map(|m| m.for_shape(shape)).unwrap_or_default();
    if !fitting.is_empty() {
        return Some(matte_alpha(&fitting, frame, w, h));
    }
    let mut out = Plane::new(w, h);
    let to_long = |p: Point| frame.norm_to_long(p);
    // `img`/`log_l` are before exposure: range masks select on the exposed values.
    let gain = ev.exp2();
    match shape {
        MaskShape::Linear { start, end } => {
            let (a, b) = (to_long(*start), to_long(*end));
            let d = b - a;
            let len2 = d.dot(d).max(1e-12);
            for_each_pos(frame, w, h, &mut out, |p, _| {
                let t = ((p - a).dot(d) / len2) as f32;
                1.0 - smooth(0.0, 1.0, t)
            });
        }
        MaskShape::Radial { center, rx, ry, angle, feather, invert } => {
            let c = to_long(*center);
            let (s, co) = (-angle.to_radians()).sin_cos();
            let f = (*feather / 100.0).clamp(0.0, 1.0) as f32;
            let (rx, ry) = (rx.max(1e-6), ry.max(1e-6));
            let inv = *invert;
            for_each_pos(frame, w, h, &mut out, |p, _| {
                let d = p - c;
                let (x, y) = (d.x * co - d.y * s, d.x * s + d.y * co);
                let r = ((x / rx).powi(2) + (y / ry).powi(2)).sqrt() as f32;
                let a = 1.0 - smooth(1.0 - f.max(0.01), 1.0, r);
                if inv { 1.0 - a } else { a }
            });
        }
        MaskShape::Brush { strokes } => rasterize_brush(strokes, frame, guide, &mut out)?,
        MaskShape::LuminanceRange { lo, hi, lo_feather, hi_feather } => {
            let (_, log_l) = guide?;
            let (lo, hi, lf, hf) = (*lo as f32, *hi as f32, (*lo_feather as f32).max(1e-3), (*hi_feather as f32).max(1e-3));
            zip_rows(&mut out, log_l, |v, l| {
                // map log luminance to a 0..1 perceptual scale (−8..+4 EV)
                let y = ((l + ev + 8.0) / 12.0).clamp(0.0, 1.0);
                *v = smooth(lo - lf, lo, y) * (1.0 - smooth(hi, hi + hf, y));
            });
        }
        MaskShape::ColorRange { samples, refine } => {
            let (img, _) = guide?;
            let tol = color_range_tolerance(*refine);
            // (a settings value built in code can skip the deserializer's cap: cost is pixels x samples)
            let samples: Vec<[f32; 3]> =
                samples.iter().take(lightcraft_develop::MAX_COLOR_RANGE_SAMPLES).map(|s| [s[0] as f32, s[1] as f32, s[2] as f32]).collect();
            for_rows(&mut out.data, w, |y, row| {
                let Some(src) = img.data.get(y * w..y * w + row.len()) else { return };
                for (v, c) in row.iter_mut().zip(src) {
                    let lab = lightcraft_color::perceptual::oklab_from_2020(tonemap_for_select(c.map(|v| v * gain)));
                    let d = samples.iter().map(|s| color_range_distance(lab, *s)).fold(f32::MAX, f32::min);
                    *v = 1.0 - smooth(tol * 0.5, tol, d);
                }
            });
        }
        MaskShape::Sky => {
            let (img, log_l) = guide?;
            // Classical sky heuristic until the segmenter lands (M12): bright, smooth, blue-ish or
            // unsaturated, and connected to the top of the frame.
            let m = frame.out_to_mask(w, h);
            for_rows(&mut out.data, w, |y, row| {
                let (Some(cs), Some(ls)) = (img.data.get(y * w..y * w + row.len()), log_l.data.get(y * w..y * w + row.len())) else { return };
                for (x, (v, (c, l))) in row.iter_mut().zip(cs.iter().zip(ls)).enumerate() {
                    let n = m.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
                    let c = c.map(|v| v * gain);
                    let l = l + ev;
                    let blue = (c[2] - c[0]).max(0.0) / (c[2] + 1e-4);
                    let top = 1.0 - smooth(0.25, 0.7, n.y as f32);
                    *v = top * smooth(-3.5, -1.0, l) * (0.4 + 0.6 * smooth(0.0, 0.3, blue).max(smooth(0.0, 1.5, l)));
                }
            });
            smooth_plane(&mut out, 0.01 * frame_px(frame, w));
        }
        MaskShape::Object { seg, detail, edge, .. } | MaskShape::Prompt { seg, detail, edge, .. } if seg.is_some() || !detail.is_empty() => {
            // Edge: below 0 a steeper transition (up to 8× the logits), above 0 feathered (up to
            // 2 % of the long edge, so previews and exports match)
            let e = (*edge / 100.0).clamp(-1.0, 1.0) as f32;
            let gain = if e < 0.0 { 1.0 - 7.0 * e } else { 1.0 };
            sample_seg(seg.as_ref(), detail, gain, frame, guide.map(|(_, log_l)| log_l), &mut out)?;
            if e > 0.0 {
                smooth_plane(&mut out, e * 0.02 * frame_px(frame, w));
            }
        }
        // not computed yet (no clicks, or a build without the model): nothing selected
        MaskShape::Object { hint, .. } if hint.is_empty() => {}
        MaskShape::Prompt { .. } => {}
        MaskShape::Subject | MaskShape::Object { .. } | MaskShape::People { .. } => {
            let (_, log_l) = guide?;
            // Saliency heuristic: centre-weighted local contrast (replaced by the segmenter in M12).
            let m = frame.out_to_mask(w, h);
            let blur = lightcraft_raster::blur::gaussian(log_l, 0.03 * frame_px(frame, w));
            for_rows(&mut out.data, w, |y, row| {
                let (Some(ls), Some(bs)) = (log_l.data.get(y * w..y * w + row.len()), blur.data.get(y * w..y * w + row.len())) else { return };
                for (x, (v, (l, b))) in row.iter_mut().zip(ls.iter().zip(bs)).enumerate() {
                    let n = m.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
                    let d = (((n.x - 0.5) / 0.35).powi(2) + ((n.y - 0.55) / 0.4).powi(2)).sqrt() as f32;
                    let contrast = (l - b).abs();
                    *v = (1.0 - smooth(0.6, 1.0, d)) * (0.5 + 0.5 * smooth(0.05, 0.6, contrast));
                }
            });
            smooth_plane(&mut out, 0.015 * frame_px(frame, w));
        }
        MaskShape::Background => {
            let mut s = shape_alpha_with(&MaskShape::Subject, frame, w, h, guide, ev, mattes)?;
            map_rows(&mut s, |v| *v = 1.0 - *v);
            out = s;
        }
        MaskShape::DepthRange { lo, hi, feather } => {
            if let Some(depth) = mattes.and_then(Mattes::depth)
                && lo.is_finite()
                && hi.is_finite()
            {
                out = depth_samples(depth, frame, w, h);
                let cell = depth_cell_px(depth, frame, w);
                // Blank warp pixels have no depth and cannot participate in the guided filter.
                if cell >= 1.0 && out.data.iter().all(|v| v.is_finite()) {
                    let (_, log_l) = guide?;
                    guided_cross_fast(log_l, &mut out, (SEG_WINDOW * cell) as f32, SEG_EPS, |_| 1.0);
                }
                // (bounded, so a hostile value can't turn the transitions into NaN)
                let (lo, hi) = ((*lo as f32).clamp(-10.0, 10.0), (*hi as f32).clamp(-10.0, 10.0));
                let f = if feather.is_nan() { 1e-3 } else { (*feather as f32).clamp(1e-3, 10.0) };
                map_rows(&mut out, |v| {
                    // (the guided filter can overshoot the map's range)
                    let d = v.clamp(0.0, 1.0);
                    *v = if d.is_finite() { smooth(lo - f, lo, d) * (1.0 - smooth(hi, hi + f, d)) } else { 0.0 };
                });
            }
        }
        MaskShape::Landscape { .. } => {}
    }
    Some(out)
}

/// A decoded [`SegMask`]: its logits and the normalized rectangle they cover.
pub struct SegGrid {
    logits: Vec<f32>,
    side: usize,
    r: [f64; 4],
}

impl SegGrid {
    pub fn new(seg: &SegMask) -> Option<SegGrid> {
        Some(SegGrid { logits: seg.logits()?, side: seg.side as usize, r: seg.bounds()? })
    }

    pub fn contains(&self, n: Point) -> bool {
        n.x >= self.r[0] && n.x <= self.r[2] && n.y >= self.r[1] && n.y <= self.r[3]
    }

    /// The bilinearly sampled logit at normalized image point `n` (cell centres at
    /// `(i + 0.5) / side` of the rectangle).
    pub fn logit(&self, n: Point) -> f32 {
        let side = self.side;
        let at = |x: usize, y: usize| self.logits.get(y.min(side - 1) * side + x.min(side - 1)).copied().unwrap_or(-16.0);
        let u = (n.x - self.r[0]) / (self.r[2] - self.r[0]);
        let v = (n.y - self.r[1]) / (self.r[3] - self.r[1]);
        let (fx, fy) = ((u * side as f64 - 0.5) as f32, (v * side as f64 - 0.5) as f32);
        let (fx, fy) = (fx.clamp(0.0, (side - 1) as f32), fy.clamp(0.0, (side - 1) as f32));
        let (x0, y0) = (fx.floor() as usize, fy.floor() as usize);
        let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
        let top = at(x0, y0) * (1.0 - tx) + at(x0 + 1, y0) * tx;
        let bot = at(x0, y0 + 1) * (1.0 - tx) + at(x0 + 1, y0 + 1) * tx;
        top * (1.0 - ty) + bot * ty
    }

    /// Output pixels per grid cell (the longer side of a cell: the grid is square over a
    /// rectangle).
    fn cell_px(&self, frame: &Frame, w: usize) -> f64 {
        let px = frame.px_per_long(w) / frame.ow.max(frame.oh).max(1e-9);
        ((self.r[2] - self.r[0]) * frame.ow).max((self.r[3] - self.r[1]) * frame.oh) * px / self.side.max(1) as f64
    }
}

/// [`sample_seg`]'s window, in grid cells (Gaussian sigma): the width of the band bilinear
/// enlargement leaves uncertain, about a cell on either side of the contour.
const SEG_WINDOW: f64 = 1.5;
/// [`sample_seg`]'s guided-filter regularization (EV² of log luminance): an edge of ~0.1 EV
/// contrast counts half.
const SEG_EPS: f32 = 0.01;

/// Stored model segmentations at each output pixel: the zoomed-in `detail` passes inside
/// their rectangles (the highest of them where they overlap), the whole-photo `seg`
/// elsewhere; the logit (times `gain`: > 1 is a harder edge) through a sigmoid. Damaged
/// data selects nothing.
///
/// Issue #3272: a model's grid is much coarser than an export (a 288² grid has ~20 px cells on
/// 24 MP), and its bilinear contour passes up to a cell from the photo's edge, so the mask spilled
/// onto the background (a bright outline under a raised Exposure). Where the grid is coarser than
/// the output, the logits are guided-filtered by the photo's log luminance ([`guided_cross_fast`]; a
/// window of [`SEG_WINDOW`] cells, so previews and exports draw the same edge): near the contour
/// the logit follows the photo's tones and its edge lands on the photo's. Filtering logits, not
/// coverage, makes the confident side win (a strip at 0.3 between 1 and 0 goes to 0, not 0.1),
/// and leaves a linear ramp of logits, where the photo has no edge, as it was. Pixels whose
/// window is all inside or all outside (|mean logit| ≥ 7, times `gain`) keep their sample exactly,
/// as do those where the photo has no edge to follow. Refine Edges
/// then works on the combined mask ([`evaluate_one`]) and finds these edges already in place.
fn sample_seg(seg: Option<&SegMask>, detail: &[SegMask], gain: f32, frame: &Frame, log_l: Option<&Plane>, out: &mut Plane) -> Option<()> {
    let (w, h) = (out.width, out.height);
    let coarse = seg.and_then(SegGrid::new);
    // (capped: a hostile document can hold many)
    let patches: Vec<SegGrid> = detail.iter().take(lightcraft_develop::segmask::MAX_DETAIL).filter_map(SegGrid::new).collect();
    if coarse.is_none() && patches.is_empty() {
        return Some(());
    }
    // (the coarsest grid sets the window: it leaves the widest uncertain band)
    let cell = coarse.iter().chain(&patches).map(|g| g.cell_px(frame, w)).fold(0.0, f64::max);
    let guide = if cell >= 1.0 { Some(log_l?) } else { None };
    let m = frame.out_to_mask(w, h);
    for_rows(&mut out.data, w, |y, row| {
        for (x, v) in row.iter_mut().enumerate() {
            let n = m.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
            let fine = patches.iter().filter(|p| p.contains(n)).map(|p| p.logit(n)).reduce(f32::max);
            *v = fine.or_else(|| coarse.as_ref().map(|c| c.logit(n))).unwrap_or(-16.0) * gain;
        }
    });
    if let Some(guide) = guide {
        guided_cross_fast(guide, out, (SEG_WINDOW * cell) as f32, SEG_EPS, |mean| 1.0 - smooth(3.0 * gain, 7.0 * gain, mean.abs()));
    }
    out.map_in_place(|l| 1.0 / (1.0 + (-l).exp()));
    Some(())
}

fn frame_px(frame: &Frame, w: usize) -> f32 {
    frame.px_per_long(w) as f32
}

fn smooth_plane(p: &mut Plane, sigma: f32) {
    *p = lightcraft_raster::blur::gaussian(p, sigma.max(0.5));
}

/// Output pixels per cell of the depth map `depth`, along the photo's long edge.
fn depth_cell_px(depth: &Plane, frame: &Frame, w: usize) -> f64 {
    frame.px_per_long(w) / depth.width.max(1) as f64
}

/// Depth ranges that need a full image guide for loupe rendering.
pub fn depth_reads_context(s: &DevelopSettings, frame: &Frame, w: usize, h: usize) -> bool {
    s.depth_map.as_ref().is_some_and(|map| {
        map.rect.is_none() && map.side > 0 && frame.px_per_long(w) >= f64::from(map.side) && evaluated(&s.masks, frame, w, h).any(selects_by_depth)
    })
}

fn depth_samples(depth: &Plane, frame: &Frame, w: usize, h: usize) -> Plane {
    use lightcraft_raster::resample::{Filter, resize};

    let oriented =
        if frame.orient == Orientation::Normal { std::borrow::Cow::Borrowed(depth) } else { std::borrow::Cow::Owned(depth.oriented(frame.orient)) };
    let ppl = frame.px_per_long(w).max(1e-9);
    let box_factor = |samples: usize, edge: f64| (samples as f64 / edge * frame.ow.max(frame.oh) / ppl).floor().clamp(1.0, 64.0) as usize;
    let bx = box_factor(oriented.width, frame.ow);
    let by = box_factor(oriented.height, frame.oh);
    let reduced;
    let base = if bx == 1 && by == 1 {
        oriented.as_ref()
    } else {
        reduced = resize(&oriented, oriented.width.div_ceil(bx), oriented.height.div_ceil(by), Filter::Box);
        &reduced
    };
    let (sx, sy) = ((base.width as f64 / frame.ow) as f32, (base.height as f64 / frame.oh) as f32);
    let o2t = frame.out_to_oriented(w, h);
    let mut out = Plane::new(w, h);
    for_rows(&mut out.data, w, |y, row| {
        for (x, v) in row.iter_mut().enumerate() {
            let source = match &frame.warp {
                Some(warp) => warp.frame(&o2t, x, y).map(|(_, source)| source),
                None => Some(o2t.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5))),
            };
            *v = source.map_or(f32::NAN, |s| bilinear(base, s.x as f32 * sx, s.y as f32 * sy));
        }
    });
    out
}

/// Invert a component over its valid support. Blank warp pixels have no depth in either selection.
pub fn invert_component_alpha(alpha: &mut Plane, shape: &MaskShape, frame: &Frame, has_depth: bool) {
    if has_depth
        && matches!(shape, MaskShape::DepthRange { .. })
        && let Some(warp) = &frame.warp
    {
        let o2t = frame.out_to_oriented(alpha.width, alpha.height);
        for_rows(&mut alpha.data, alpha.width, |y, row| {
            for (x, v) in row.iter_mut().enumerate() {
                *v = if warp.covers(&o2t, x, y) { 1.0 - *v } else { 0.0 };
            }
        });
    } else {
        map_rows(alpha, |v| *v = 1.0 - *v);
    }
}

/// The union (max) of `mattes` (0..255, over the EXIF-oriented source) at output resolution,
/// sampled like the image: user orientation, lens / perspective warp, crop and flips; area-averaged
/// first when the output is much smaller than the matte, bilinear otherwise.
fn matte_alpha(mattes: &[&Image<u8>], frame: &Frame, w: usize, h: usize) -> Plane {
    let mut out = Plane::new(w, h);
    let o2t = frame.out_to_oriented(w, h);
    let ppl = frame.px_per_long(w).max(1e-9);
    for m in mattes {
        let oriented =
            if frame.orient == Orientation::Normal { std::borrow::Cow::Borrowed(*m) } else { std::borrow::Cow::Owned(m.oriented(frame.orient)) };
        // matte px per output px
        let k = oriented.width as f64 / frame.ow * frame.ow.max(frame.oh) / ppl;
        let base = box_down(&oriented, if k >= 2.0 { (k.floor() as usize).min(64) } else { 1 });
        let (sx, sy) = ((base.width as f64 / frame.ow) as f32, (base.height as f64 / frame.oh) as f32);
        for_rows(&mut out.data, w, |y, row| {
            for (x, v) in row.iter_mut().enumerate() {
                let s = match &frame.warp {
                    Some(wp) => {
                        let Some((_, s)) = wp.frame(&o2t, x, y) else {
                            continue;
                        };
                        s
                    }
                    None => o2t.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5)),
                };
                *v = v.max(bilinear(&base, s.x as f32 * sx, s.y as f32 * sy) / 255.0);
            }
        });
    }
    out
}

/// `m` area-averaged by `f × f` (0..255 values kept); `f == 1` converts only.
fn box_down(m: &Image<u8>, f: usize) -> Plane {
    let f = f.max(1);
    let (bw, bh) = (m.width.div_ceil(f).max(1), m.height.div_ceil(f).max(1));
    let mut out = Plane::new(bw, bh);
    for_rows(&mut out.data, bw, |by, row| {
        let rows = by * f..((by + 1) * f).min(m.height);
        for (bx, v) in row.iter_mut().enumerate() {
            let cols = bx * f..((bx + 1) * f).min(m.width);
            let (mut sum, mut n) = (0u32, 0u32);
            for y in rows.clone() {
                for x in cols.clone() {
                    sum += m.data.get(y * m.width + x).copied().unwrap_or(0) as u32;
                    n += 1;
                }
            }
            *v = sum as f32 / n.max(1) as f32;
        }
    });
    out
}

/// Bilinear sample at continuous pixel coordinates (pixel centres at +0.5), edges extended.
fn bilinear(p: &Plane, x: f32, y: f32) -> f32 {
    // (held a pixel outside, which reads the same edge: an infinite coordinate reads the edge
    // instead of a NaN weight and a neighbour index past isize::MAX)
    let (fx, fy) = (x.clamp(-1.0, p.width as f32 + 1.0) - 0.5, y.clamp(-1.0, p.height as f32 + 1.0) - 0.5);
    let (x0, y0) = (fx.floor(), fy.floor());
    let (tx, ty) = (fx - x0, fy - y0);
    let (x0, y0) = (x0 as isize, y0 as isize);
    let a = p.get_clamped(x0, y0) + (p.get_clamped(x0 + 1, y0) - p.get_clamped(x0, y0)) * tx;
    let b = p.get_clamped(x0, y0 + 1) + (p.get_clamped(x0 + 1, y0 + 1) - p.get_clamped(x0, y0 + 1)) * tx;
    a + (b - a) * ty
}

/// A rough display mapping for colour picking (so samples taken on screen match).
pub(crate) fn tonemap_for_select(c: [f32; 3]) -> [f32; 3] {
    // (a channel can lie far below 0 in a source decoded for a look, which only the CPU renders: no pole at −1)
    c.map(|v| v / (1.0 + v.max(0.0)))
}

/// How far apart two selection-space OkLab colours are for a colour range: a, b at full weight, L
/// at a quarter (`mask.wgsl` kind 3 does the same).
pub(crate) fn color_range_distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2) + 0.25 * (a[0] - b[0]).powi(2)).sqrt()
}

/// Colour range: the OkLab distance (a, b at full weight, L at a quarter) at which a pixel leaves
/// the selection for a Refine amount of 0..100. A pixel is fully selected up to half of it and
/// fades out over the other half (CPU here, `mask.wgsl` kind 3; both take this value).
///
/// Issue #157: `0.04 + 0.16·refine` selected the whole photo. Through [`tonemap_for_select`] a
/// slightly teal mid-grey (sRGB 120,150,155) and a neutral light grey (200,198,195) are only ~0.063
/// apart — L 0.60 vs 0.72, a/b ≤ 0.02 — so at the default Refine 50 (full selection below 0.06)
/// the grey patch was 99 % selected, and at Refine 85 / 100 still most of it. A JND is ~0.01 on
/// this scale, so Refine 50 now holds a surface up to ~2 JND from its sample and drops everything
/// beyond ~4.5 (full to 0.0225, gone at 0.045); Refine 85 is gone at 0.066, past that grey patch;
/// Refine 100 reaches 0.075 and Refine 0 is the sample's own shade (full to 0.0075, gone at 0.015).
pub fn color_range_tolerance(refine: f64) -> f32 {
    0.015 + 0.06 * (refine / 100.0).clamp(0.0, 1.0) as f32
}

/// A brush stroke resolved to output pixels: dab centres (spacing r/4 along the path), radius,
/// hard-core radius, flow and density (0..1), and whether it erases.
pub struct BrushDabs {
    pub dabs: Vec<Point>,
    pub r: f64,
    pub hard: f64,
    pub flow: f32,
    pub density: f32,
    pub erase: bool,
    /// Auto Mask: paint only pixels like the one under each dab, then snap to edges.
    pub auto: bool,
    /// Pen pressure (0..1) of each dab, parallel to `dabs`; empty when the stroke has no pressure data (full pressure).
    pub pressure: Vec<f32>,
    /// What each dab adds under process V15 ([`travel_flow`], pressure applied), parallel to `dabs`;
    /// empty before V15, where every dab adds the stroke's flow.
    pub flows: Vec<f32>,
    /// The stroke's edge is feathered as one dab's is (process V16, [`stroke_feather`]), unless it
    /// is an Auto Mask stroke: its edge follows the photo's, not the feather, and it keeps V15's
    /// accumulation, which its colour weighting stays stable under.
    pub feather_by_stroke: bool,
}

impl BrushDabs {
    /// Radius, hard core and flow of dab `i`, pen pressure applied ([`pressure_radius`], [`pressure_flow`]);
    /// under process V15 the flow is what the dab adds for the distance it travelled ([`travel_flow`]).
    pub fn dab(&self, i: usize) -> (f64, f64, f32) {
        let (r, hard, flow) = self.pressed(i);
        (r, hard, self.flows.get(i).copied().unwrap_or(flow))
    }

    /// [`Self::dab`] with the stroke's flow for every dab, as before process V15.
    fn pressed(&self, i: usize) -> (f64, f64, f32) {
        match self.pressure.get(i) {
            Some(&p) => {
                let r = pressure_radius(self.r, p);
                (r, if self.r > 0.0 { self.hard * r / self.r } else { self.hard }, pressure_flow(self.flow, p))
            }
            None => (self.r, self.hard, self.flow),
        }
    }

    /// Give every dab what it adds for the distance it travelled ([`travel_flow`], process V15).
    fn flow_by_travel(mut self) -> BrushDabs {
        let flows = (0..self.dabs.len())
            .map(|i| {
                let (r, _, flow) = self.pressed(i);
                // the first dab counts one radius: a click paints its flow, as before
                let dist = match (i.checked_sub(1).and_then(|j| self.dabs.get(j)), self.dabs.get(i)) {
                    (Some(a), Some(b)) => a.dist(*b),
                    _ => r,
                };
                travel_flow(flow, dist, r)
            })
            .collect();
        self.flows = flows;
        self
    }
}

/// Whether a brush stroke's edge is feathered as one dab's is (process V16 on): its coverage is
/// [`stroke_coverage`] of its Flow build-up and its dabs' highest falloff, not every dab's falloff
/// accumulated ([`accumulate`]), which piles the soft edges of overlapping dabs up into a hard one.
pub fn stroke_feather(s: &lightcraft_develop::DevelopSettings) -> bool {
    s.process.process() >= lightcraft_develop::Process::V16
}

/// One dab's paint at a pixel of a stroke under [`stroke_feather`]: the Flow build-up `build` grows
/// by the dab's `flow` wherever the dab reaches, and the edge `edge` keeps the highest falloff
/// `falloff`. A dab with no Flow (at pen pressure 0) paints nothing and shapes nothing. (Auto Mask
/// strokes don't take this: [`BrushDabs::feather_by_stroke`].)
#[inline]
pub fn feather_dab(build: &mut f32, edge: &mut f32, falloff: f32, flow: f32) {
    if flow.is_nan() || flow <= 0.0 {
        return;
    }
    *build = accumulate(*build, 1.0, flow, 1.0);
    *edge = edge.max(falloff);
}

/// A stroke's coverage under [`stroke_feather`] from its Flow build-up and its edge
/// ([`feather_dab`]), up to its density. At Flow 100 the build-up is full wherever a dab reaches,
/// so a stroke's edge falls off over the feather exactly as one dab's does; below it, the build-up
/// is [`travel_flow`]'s, as under V15, shaped by the same edge.
#[inline]
pub fn stroke_coverage(build: f32, edge: f32, density: f32) -> f32 {
    (build * edge).min(density)
}

/// Whether brush Flow is the coverage a stroke adds per brush radius it travels (process V15 on), as
/// in Lightroom, rather than what every dab adds whatever the spacing of the dabs.
pub fn flow_per_radius(s: &lightcraft_develop::DevelopSettings) -> bool {
    s.process.process() >= lightcraft_develop::Process::V15
}

/// What one dab adds to a stroke's coverage when Flow is coverage per brush radius travelled
/// (process V15): `1 − (1 − flow)^(dist / r)` for a dab `dist` past the previous one, brush radius
/// `r`. A stroke then covers a point it passes over for a length `L` by `1 − (1 − flow)^(L / r)`
/// however densely its dabs lie: a straight stroke's centre (`L` = 2 r) by 44 % at Flow 25, 75 % at
/// Flow 50 and fully at 100, as Lightroom Classic's strokes measure on a grey card (#4045).
pub fn travel_flow(flow: f32, dist: f64, r: f64) -> f32 {
    if flow.is_nan() || flow <= 0.0 {
        return 0.0;
    }
    if flow >= 1.0 {
        return 1.0;
    }
    // (a degenerate radius or distance counts one radius; a long jump at most saturates)
    let t = if r > 0.0 && dist.is_finite() { (dist / r).clamp(0.0, 64.0) } else { 1.0 };
    1.0 - (1.0 - flow).powf(t as f32)
}

/// The radius of a dab of a brush of radius `r` (pixels) painted at pen pressure `p` (0..1): from a tenth of the
/// brush at the lightest touch to the full brush at full pressure, never below half a pixel.
#[inline]
pub fn pressure_radius(r: f64, p: f32) -> f64 {
    let p = if p.is_nan() { 1.0 } else { f64::from(p.clamp(0.0, 1.0)) };
    (r * (0.1 + 0.9 * p)).max(0.5).min(r.max(0.5))
}

/// The flow (0..1) of a dab painted at pen pressure `p` (0..1): proportional to the pressure.
#[inline]
pub fn pressure_flow(flow: f32, p: f32) -> f32 {
    let p = if p.is_nan() { 1.0 } else { p.clamp(0.0, 1.0) };
    flow * p
}

/// Pressures for the `added` dabs [`push_dabs`] just laid from a sample at pressure `from` to one at `to`: evenly
/// interpolated, the last one at `to`, as the dabs themselves are placed.
pub fn push_pressures(pressure: &mut Vec<f32>, added: usize, from: f32, to: f32) {
    for k in 1..=added {
        pressure.push(from + (to - from) * k as f32 / added as f32);
    }
}

/// Output pixels a brush sample must move from the last dab to count as movement: below this the
/// pointer is held still (the same screen position mapped again, up to float rounding).
const STATIONARY_PX: f64 = 1e-6;

/// Most dabs one stroke holds (32 MiB of centres). A segment is capped on its own, but a stroke of
/// many hostile segments (an agent, a crafted XMP or catalog) would otherwise add up without
/// bound; past this the rest of the stroke lays nothing (#1520).
pub const MAX_STROKE_DABS: usize = 2_000_000;

/// The dabs of stroke `s` in a `w × h` output.
pub fn brush_dabs(s: &BrushStroke, frame: &Frame, w: usize, h: usize) -> BrushDabs {
    brush_dabs_within(s, frame, w, h, MAX_STROKE_DABS)
}

/// [`brush_dabs`] stopping at `max` dabs instead of [`MAX_STROKE_DABS`].
///
/// For a caller that discards a stroke past a threshold of its own: it builds to that threshold
/// rather than to the stroke budget and throws the difference away. The GPU path leaves a brush past
/// its own limit to the CPU (with Auto Mask, past 4096 dabs in total) and the Auto Mask spot window
/// rejects past 200,000, far below the two million a single stroke may otherwise construct first
/// (#1520).
///
/// Ask for one more than the threshold to tell "at it" from "past it": a result shorter than
/// `max` is the whole stroke.
pub fn brush_dabs_within(s: &BrushStroke, frame: &Frame, w: usize, h: usize, max: usize) -> BrushDabs {
    let to_out = frame.mask_to_out(w, h);
    let ppl = frame.px_per_long(w);
    let r = (s.size * ppl).max(0.5);
    let hard = r * (1.0 - (s.feather / 100.0).clamp(0.0, 1.0));
    // Densify the path so dabs overlap (spacing r/4). Coverage builds up by passes, not by how
    // long the button is held: a sample where the pointer hasn't moved (a stationary hold records
    // one per frame) lays no dab, so waiting in place adds nothing (#518).
    let mut dabs: Vec<Point> = Vec::new();
    let mut pressure: Vec<f32> = Vec::new();
    let with_pressure = !s.pressure.is_empty();
    let mut prev = None;
    let mut prev_p = 1.0;
    let mut emitted = 0usize;
    for (i, p) in s.points.iter().enumerate() {
        if emitted >= max {
            break;
        }
        // (a point the warp can't place lays no dab, rather than one at its unwarped place)
        let Some(q) = to_out(*p) else { continue };
        let before = dabs.len();
        if push_dabs_within(&mut dabs, &mut emitted, prev, q, r, max) {
            let pq = s.pressure_at(i);
            if with_pressure {
                // the first dab of the stroke has nothing to interpolate from
                let from = if prev.is_some() { prev_p } else { pq };
                push_pressures(&mut pressure, dabs.len() - before, from, pq);
            }
            prev = Some(q);
            prev_p = pq;
        }
    }
    let bd = BrushDabs {
        dabs,
        r,
        hard,
        flow: (s.flow / 100.0).clamp(0.0, 1.0) as f32,
        density: (s.density / 100.0).clamp(0.0, 1.0) as f32,
        erase: s.erase,
        auto: s.auto_mask,
        pressure,
        flows: Vec::new(),
        feather_by_stroke: frame.brush_stroke_feather && !s.auto_mask,
    };
    if frame.brush_flow_per_radius { bd.flow_by_travel() } else { bd }
}

/// Distance between consecutive dabs of a brush of radius `r` (pixels): a quarter of the radius,
/// so neighbouring dabs overlap and a stroke reads as continuous however fast it was painted.
#[inline]
pub fn dab_spacing(r: f64) -> f64 {
    (r / 4.0).max(0.5)
}

/// Append the dabs of one path segment, from the previous sample `prev` (already stamped) to `q`,
/// for a brush of radius `r`: evenly spaced at most [`dab_spacing`] apart, ending on `q`. The
/// committed stroke ([`brush_dabs`]) and the live one the UI draws while the button is held place
/// their dabs with this, so they cover the same pixels (issue #517). A sample where the pointer
/// hasn't moved (a stationary hold records one per frame) or that is not a finite point lays
/// nothing, so holding the brush still adds no coverage (#518). Returns whether `q` was stamped;
/// callers move `prev` on only then. A stroke holding [`MAX_STROKE_DABS`] takes no more.
pub fn push_dabs(dabs: &mut Vec<Point>, prev: Option<Point>, q: Point, r: f64) -> bool {
    let mut emitted = dabs.len();
    push_dabs_counted(dabs, &mut emitted, prev, q, r)
}

/// Append one segment using a persistent count of all dabs emitted for this stroke, including
/// dabs no longer held in `dabs`. Incremental callers retain `emitted` when clearing their buffer;
/// it advances only by the number actually appended. Acceptance and spacing match [`push_dabs`].
pub fn push_dabs_counted(dabs: &mut Vec<Point>, emitted: &mut usize, prev: Option<Point>, q: Point, r: f64) -> bool {
    push_dabs_within(dabs, emitted, prev, q, r, MAX_STROKE_DABS)
}

/// [`push_dabs_counted`] against a caller's own budget rather than [`MAX_STROKE_DABS`].
///
/// A caller that will not look at more than `max` dabs should build no more than `max`: a length
/// check after the vector exists bounds nothing, it only throws away what was already paid for
/// (#1520).
pub fn push_dabs_within(dabs: &mut Vec<Point>, emitted: &mut usize, prev: Option<Point>, q: Point, r: f64, max: usize) -> bool {
    let room = max.min(MAX_STROKE_DABS).saturating_sub(*emitted);
    if room == 0 || !(q.x.is_finite() && q.y.is_finite()) {
        return false;
    }
    let before = dabs.len();
    if let Some(prev) = prev {
        let dist = prev.dist(q);
        if dist.is_nan() || dist <= STATIONARY_PX {
            return false;
        }
        let n = (dist / dab_spacing(r)).ceil();
        // a hostile or degenerate segment (huge) gets no in-between dabs rather than a huge
        // allocation: 1 M dabs is far more than any on-screen stroke needs
        let n = if n.is_finite() && n <= 1_000_000.0 { n.max(0.0) as usize } else { 0 };
        // the in-between dabs and `q` together fit what is left of the stroke's budget
        let n = n.min(room);
        for k in 1..n {
            dabs.push(prev.lerp(q, k as f64 / n as f64));
        }
    }
    dabs.push(q);
    *emitted += dabs.len() - before;
    true
}

/// How much one dab paints at distance `dd` from its centre: 1 inside the hard core `hard`,
/// smoothly falling to 0 at the radius `r`.
#[inline]
pub fn dab_alpha(dd: f64, r: f64, hard: f64) -> f32 {
    if dd > r {
        0.0
    } else if dd <= hard {
        1.0
    } else {
        1.0 - smooth(hard as f32, r as f32, dd as f32)
    }
}

/// A stroke's coverage `v` after another dab paints `a` there: flow accumulates up to density.
#[inline]
pub fn accumulate(v: f32, a: f32, flow: f32, density: f32) -> f32 {
    (v + a * flow * (1.0 - v)).min(density)
}

/// Auto Mask tolerances: a pixel takes a dab's paint fully up to half of these from the colour
/// under the dab centre, none beyond them (log2 luminance, chromaticity `rgb / Y`).
pub const AUTO_TOL_EV: f32 = 0.5;
pub const AUTO_TOL_CHROMA: f32 = 0.25;

/// Chromaticity `rgb / Y` (as colour noise reduction uses it).
#[inline]
pub fn chromaticity(c: [f32; 3]) -> [f32; 3] {
    let y = lightcraft_color::luminance_2020(c).max(1e-6);
    [c[0] / y, c[1] / y, c[2] / y]
}

/// Auto Mask: how much a pixel (log luminance `l`, chromaticity `ch`) is like the reference.
#[inline]
pub fn auto_similarity(l: f32, ch: [f32; 3], rl: f32, rch: [f32; 3]) -> f32 {
    let dl = (l - rl) / AUTO_TOL_EV;
    let dc = ((ch[0] - rch[0]).powi(2) + (ch[1] - rch[1]).powi(2) + (ch[2] - rch[2]).powi(2)).sqrt() / AUTO_TOL_CHROMA;
    1.0 - smooth(0.5, 1.0, (dl * dl + dc * dc).sqrt())
}

/// The output pixel a dab at `d` samples its reference colour from. The position is taken at f32
/// precision (like the GPU kernel): a dab on a pixel boundary must not fall on either side of it
/// by an f64 rounding error, which depends on where the window of a zoomed view starts.
#[inline]
pub fn dab_pixel(d: Point, w: usize, h: usize) -> usize {
    let x = ((d.x as f32).floor().max(0.0) as usize).min(w - 1);
    let y = ((d.y as f32).floor().max(0.0) as usize).min(h - 1);
    y * w + x
}

/// Guided-filter refinement of an Auto Mask stroke of radius `r` px: (sigma px, epsilon EV²). The
/// stroke keeps the larger of its own and the refined alpha.
pub fn auto_refine(r: f64) -> (f32, f32) {
    ((0.25 * r).max(1.0) as f32, 0.02)
}

/// A guided filter's linear model at each pixel (`q = a · guide + b`, coefficients averaged over
/// the windows that hold the pixel), the window mean of the filtered plane and, when asked for,
/// how much of an edge the guide has there (`var / (var + eps)`, averaged like the coefficients:
/// 0 where the guide is flat and the model is only a blur).
struct Guided {
    a: Plane,
    b: Plane,
    mean: Plane,
    edge: Option<Plane>,
}

/// The guided filter (He, Sun and Tang) of `p` steered by `guide`, both the same size: Gaussian
/// windows of `sigma` px, `eps` the regularization (in guide units squared).
fn guided_coeffs(guide: &Plane, p: &Plane, sigma: f32, eps: f32, with_edge: bool) -> Guided {
    use lightcraft_raster::blur::gaussian;
    let mi = gaussian(guide, sigma);
    let mp = gaussian(p, sigma);
    let cip = gaussian(&guide.zip_map(p, |a, b| a * b), sigma);
    let cii = gaussian(&guide.map(|a| a * a), sigma);
    let mut a = Plane::new(p.width, p.height);
    let mut b = Plane::new(p.width, p.height);
    let mut edge = Plane::new(if with_edge { p.width } else { 0 }, if with_edge { p.height } else { 0 });
    let w = p.width;
    fn rows(q: &Plane, y: usize, n: usize) -> Option<&[f32]> {
        q.data.get(y * q.width..y * q.width + n)
    }
    for_rows(&mut a.data, w, |y, row| {
        let (Some(cii), Some(mi), Some(cip), Some(mp)) =
            (rows(&cii, y, row.len()), rows(&mi, y, row.len()), rows(&cip, y, row.len()), rows(&mp, y, row.len()))
        else {
            return;
        };
        for ((((k, cii), mi), cip), mp) in row.iter_mut().zip(cii).zip(mi).zip(cip).zip(mp) {
            let var = (cii - mi * mi).max(0.0);
            *k = (cip - mi * mp) / (var + eps);
        }
    });
    for_rows(&mut b.data, w, |y, row| {
        let (Some(a), Some(mi), Some(mp)) = (rows(&a, y, row.len()), rows(&mi, y, row.len()), rows(&mp, y, row.len())) else {
            return;
        };
        for (((v, k), mi), mp) in row.iter_mut().zip(a).zip(mi).zip(mp) {
            *v = mp - k * mi;
        }
    });
    if with_edge {
        for_rows(&mut edge.data, w, |y, row| {
            let (Some(cii), Some(mi)) = (rows(&cii, y, row.len()), rows(&mi, y, row.len())) else {
                return;
            };
            for ((e, cii), mi) in row.iter_mut().zip(cii).zip(mi) {
                let var = (cii - mi * mi).max(0.0);
                *e = var / (var + eps);
            }
        });
    }
    Guided { a: gaussian(&a, sigma), b: gaussian(&b, sigma), mean: mp, edge: with_edge.then(|| gaussian(&edge, sigma)) }
}

/// Guided filter of `p` steered by `guide` (He et al.), clamped to 0..1: `p`'s edges snap to the
/// guide's.
pub fn guided_cross(guide: &Plane, p: &Plane, sigma: f32, eps: f32) -> Plane {
    let g = guided_coeffs(guide, p, sigma, eps, false);
    let mut q = Plane::new(p.width, p.height);
    let w = q.width;
    for_rows(&mut q.data, w, |y, row| {
        let n = row.len();
        let (Some(a), Some(b), Some(gd)) = (g.a.data.get(y * w..y * w + n), g.b.data.get(y * w..y * w + n), guide.data.get(y * w..y * w + n)) else {
            return;
        };
        for (((v, a), b), gd) in row.iter_mut().zip(a).zip(b).zip(gd) {
            *v = (a * gd + b).clamp(0.0, 1.0);
        }
    });
    q
}

/// The guided filter's linear coefficients, for evaluating the fit on a guide at another resolution.
pub(crate) fn guided_cross_coeffs(guide: &Plane, p: &Plane, sigma: f32, eps: f32) -> (Plane, Plane) {
    let g = guided_coeffs(guide, p, sigma, eps, false);
    (g.a, g.b)
}

/// [`guided_cross`] in its subsampled form (He and Sun, "Fast Guided Filter", 2015, as
/// [`crate::local::guided_fast`] is of the self-guided filter, at its step), in place and
/// unclamped, for a `p` that is smooth at the window's scale (a mask enlarged from a model's grid):
/// the linear model is fitted on both planes box-reduced to about 3 px of window, sampled
/// bilinearly and applied to the full-resolution guide, which is where the edge comes from. A
/// pixel moves to the filtered value by `weight` of its window mean of `p` times how much of an
/// edge the guide has there (0 keeps it exactly: where the photo is flat the filter could only
/// blur `p`). Extra memory: the reduced planes only (the coefficients are sampled per pixel, not
/// enlarged into planes).
fn guided_cross_fast(guide: &Plane, p: &mut Plane, sigma: f32, eps: f32, weight: impl Fn(f32) -> f32 + Sync + Send) {
    use lightcraft_raster::resample::{Filter, resize};
    let (w, h) = (p.width, p.height);
    if guide.width != w || guide.height != h || w == 0 || h == 0 || !sigma.is_finite() {
        return;
    }
    // (a window past the whole frame fits one model to it all)
    let sigma = sigma.clamp(0.5, w.max(h) as f32);
    let s = crate::local::guided_fast_step(sigma);
    let (lw, lh) = (w.div_ceil(s).max(1), h.div_ceil(s).max(1));
    let g = guided_coeffs(&resize(guide, lw, lh, Filter::Box), &resize(p, lw, lh, Filter::Box), sigma / s as f32, eps, true);
    let Some(edge) = &g.edge else {
        return;
    };
    // (the reduced planes span the same frame: their pixel per full pixel)
    let (kx, ky) = (lw as f32 / w as f32, lh as f32 / h as f32);
    for_rows(&mut p.data, w, |y, row| {
        let fy = (y as f32 + 0.5) * ky;
        for (x, (v, i)) in row.iter_mut().zip(guide.row(y)).enumerate() {
            let fx = (x as f32 + 0.5) * kx;
            let k = weight(bilinear(&g.mean, fx, fy));
            // (no edge in the photo: nothing to follow, keep the sample)
            let k = if k > 0.0 { k * smooth(0.05, 1.0, bilinear(edge, fx, fy)) } else { 0.0 };
            if k > 0.0 {
                let q = bilinear(&g.a, fx, fy) * i + bilinear(&g.b, fx, fy);
                *v += (q - *v) * k;
            }
        }
    });
}

/// Whether the strokes of one brush mask hold more dabs than the mask's shared budget ([`MAX_STROKE_DABS`]), so that
/// rasterizing it would leave later strokes (an erase among them) unapplied. Callers that can fail check this and
/// report an error rather than render a wrong mask.
pub fn brush_over_budget(strokes: &[BrushStroke], frame: &Frame, w: usize, h: usize) -> bool {
    let mut room = MAX_STROKE_DABS;
    for s in strokes {
        if s.points.is_empty() {
            continue;
        }
        if room == 0 {
            return true;
        }
        let n = brush_dabs_within(s, frame, w, h, room).dabs.len();
        if n >= room {
            // the budget is exactly filled, or the stroke was cut off at it: one more dab says which (a stroke
            // already at its own cap [`MAX_STROKE_DABS`] is cut off, whatever it would have held)
            if room >= MAX_STROKE_DABS || brush_dabs_within(s, frame, w, h, room + 1).dabs.len() > room {
                return true;
            }
        }
        room -= n;
    }
    false
}

/// The pixels stroke `bd`'s dabs can reach in a `w × h` output, `(x0, y0, x1, y1)` (end
/// exclusive, empty when it has no dabs): its dabs' centres ± its radius (pen pressure only shrinks it).
fn stroke_bounds(bd: &BrushDabs, w: usize, h: usize) -> (usize, usize, usize, usize) {
    let (mut x0, mut y0, mut x1, mut y1) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for d in bd.dabs.iter().filter(|d| d.x.is_finite() && d.y.is_finite()) {
        (x0, y0, x1, y1) = (x0.min(d.x - bd.r), y0.min(d.y - bd.r), x1.max(d.x + bd.r), y1.max(d.y + bd.r));
    }
    if x0 > x1 || y0 > y1 {
        return (0, 0, 0, 0);
    }
    let clip = |v: f64, n: usize| v.clamp(0.0, n as f64) as usize;
    let (x0, y0) = (clip(x0.floor(), w), clip(y0.floor(), h));
    (x0, y0, clip(x1.ceil(), w).max(x0), clip(y1.ceil(), h).max(y0))
}

/// Stamp the dabs in image coordinates into the local alpha plane at `origin`.
fn stamp_stroke(bd: &BrushDabs, bounds: (usize, usize, usize, usize), origin: (usize, usize), guide: Option<(&Rgb32f, &Plane)>, alpha: &mut Plane) {
    let (left, top, right, bottom) = bounds;
    let (width, height) = (right - left, bottom - top);
    // Cache colour only when the dabs overlap enough to pay for visiting their bounding rectangle.
    // A long thin diagonal can have a large rectangle but touch few of its pixels.
    let chroma = guide
        .filter(|_| bd.dabs.len() as f64 * bd.r * bd.r > (width * height) as f64)
        .map(|(img, _)| Rgb32f::from_fn(width, height, |x, y| chromaticity(img.get(left + x, top + y))));
    let mut edge = bd.feather_by_stroke.then(|| Plane::new(alpha.width, alpha.height));
    for (k, d) in bd.dabs.iter().enumerate() {
        let (r, hard, flow) = bd.dab(k);
        let refc = guide.map(|(img, log_l)| {
            let j = dab_pixel(*d, img.width, img.height);
            (img, log_l, log_l.data[j], chromaticity(img.data[j]))
        });
        let x0 = ((d.x - r).floor() as usize).max(left);
        let x1 = ((d.x + r).ceil() as usize).min(right);
        let y0 = ((d.y - r).floor() as usize).max(top);
        let y1 = ((d.y + r).ceil() as usize).min(bottom);
        // Reject the corners cheaply. Leave ties at the circle boundary to the original distance test.
        let outer2 = r.next_up().powi(2);
        for y in y0..y1 {
            for x in x0..x1 {
                let delta = Point::new(x as f64 + 0.5, y as f64 + 0.5) - *d;
                if delta.dot(delta) > outer2 {
                    continue;
                }
                let dd = delta.len();
                if dd > r {
                    continue;
                }
                let i = (y - origin.1) * alpha.width + (x - origin.0);
                let falloff = dab_alpha(dd, r, hard);
                if let Some(edge) = &mut edge {
                    feather_dab(&mut alpha.data[i], &mut edge.data[i], falloff, flow);
                } else {
                    let sim = refc.map_or(1.0, |(img, log_l, rl, rch)| {
                        let ch = chroma.as_ref().map_or_else(|| chromaticity(img.get(x, y)), |c| c.get(x - left, y - top));
                        auto_similarity(log_l.get(x, y), ch, rl, rch)
                    });
                    alpha.data[i] = accumulate(alpha.data[i], falloff * sim, flow, bd.density);
                }
            }
        }
    }
    if let Some(edge) = edge {
        for (v, e) in alpha.data.iter_mut().zip(edge.data) {
            *v = stroke_coverage(*v, e, bd.density);
        }
    }
}

/// Stamp brush strokes into `out` (max-combine; erase strokes subtract). Auto Mask strokes weight
/// each dab by [`auto_similarity`] to the pixel under its centre and are refined with
/// [`guided_cross`] on log luminance.
pub(crate) fn rasterize_brush(strokes: &[BrushStroke], frame: &Frame, guide: Option<(&Rgb32f, &Plane)>, out: &mut Plane) -> Option<()> {
    let (w, h) = (out.width, out.height);
    if w == 0 || h == 0 {
        return Some(());
    }
    // one dab budget for the whole mask, as the GPU path keeps: a stroke's own cap alone let a
    // thousand far-flung two-point strokes build and stamp a billion dabs
    let mut room = MAX_STROKE_DABS;
    for s in strokes {
        if room == 0 {
            break;
        }
        let bd = brush_dabs_within(s, frame, w, h, room);
        room = room.saturating_sub(bd.dabs.len());
        let bounds @ (x0, y0, x1, y1) = stroke_bounds(&bd, w, h);
        if x0 == x1 || y0 == y1 {
            continue;
        }
        let guide = if bd.auto { Some(guide?) } else { None };
        let refine = guide.map(|(_, log_l)| (log_l, auto_refine(bd.r)));
        // The guide first averages the samples, then averages the resulting coefficients.
        // Each average reaches the sum of the three Gaussian box radii along either axis.
        let margin = refine.map_or(0, |(_, (sigma, _))| 2 * lightcraft_raster::blur::box_radii(sigma).iter().sum::<usize>());
        let (left, top) = (x0.saturating_sub(margin), y0.saturating_sub(margin));
        let (right, bottom) = (x1.saturating_add(margin).min(w), y1.saturating_add(margin).min(h));
        let mut alpha = Plane::new(right - left, bottom - top);
        stamp_stroke(&bd, bounds, (left, top), guide, &mut alpha);
        if let Some((log_l, (sigma, eps))) = refine {
            let crop = (alpha.width != w || alpha.height != h).then(|| log_l.crop(left, top, alpha.width, alpha.height));
            let q = guided_cross(crop.as_ref().unwrap_or(log_l), &alpha, sigma, eps);
            for (v, refined) in alpha.data.iter_mut().zip(q.data) {
                *v = v.max(refined);
            }
        }
        for (y, row) in alpha.data.chunks_exact(alpha.width).enumerate() {
            for (o, &a) in out.row_mut(top + y)[left..right].iter_mut().zip(row) {
                *o = if bd.erase { *o * (1.0 - a) } else { o.max(a) };
            }
        }
    }
    Some(())
}

#[cfg(test)]
mod tests;
