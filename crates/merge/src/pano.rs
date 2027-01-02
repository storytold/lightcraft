//! Panorama stitching.
//!
//! 1. Features ([`crate::features`]) on each frame at ≤ 1000 px, pairwise matching and RANSAC
//!    homographies, largest connected set ([`camera`]).
//! 2. Camera rotations + focal lengths: initialised from the homographies, bundle-adjusted,
//!    straightened ([`camera`]).
//! 3. Projection: spherical, cylindrical or perspective (rectilinear), or chosen automatically
//!    from the field of view ([`choose_projection`]).
//! 4. Exposure compensation: EXIF exposure, then per-image gains solved from the mean intensities
//!    of every overlap (Brown & Lowe's gain compensation, a small linear least-squares problem
//!    with a prior pulling gains towards 1).
//! 5. Seams: each canvas pixel belongs to the image whose centre-weighted feather weight is
//!    highest there (Voronoi-like seams away from image borders); multi-band blending in log space
//!    ([`blend`]).
//! 6. Boundary warp, auto crop, fill edges ([`finish`]).

pub mod blend;
pub mod camera;
pub mod finish;
pub mod project;

use lightcraft_raster::{Plane, Rgb32f};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

pub use project::Projection;

use crate::frame::{Frame, FrameColor, consensus_multipliers};
use crate::linalg;
use crate::{MergeError, Progress, Result, check};
use blend::{Blender, Buf, push_pull};
use camera::Camera;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PanoOptions {
    pub projection: Projection,
    /// 0..100.
    pub boundary_warp: f64,
    pub auto_crop: bool,
    pub fill_edges: bool,
    /// Output size limit (megapixels); the panorama is scaled down to fit. At most
    /// [`MAX_MEGAPIXELS`] (the default: the photos' own resolution).
    pub max_megapixels: f64,
}

impl Default for PanoOptions {
    fn default() -> Self {
        PanoOptions { projection: Projection::Auto, boundary_warp: 0.0, auto_crop: false, fill_edges: false, max_megapixels: MAX_MEGAPIXELS }
    }
}

/// The largest panorama, in megapixels (Lightroom's limit too); a bigger one is scaled down.
pub const MAX_MEGAPIXELS: f64 = 512.0;

/// The smallest output size limit the stitch keeps, in megapixels: a smaller one is raised to it.
/// Photos with fewer pixels still make a smaller panorama (they are never scaled up).
pub const MIN_MEGAPIXELS: f64 = 0.1;

/// Most frames one stitch accepts: pair matching compares every pair of frames (n(n−1)/2 runs), so an
/// unbounded frame count is quadratic CPU as well as quadratic memory while the frames load. A panorama
/// with more than [`MAX_FRAMES`] shots is refused with an error, not attempted.
pub const MAX_FRAMES: usize = 256;

/// The longest edge of a panorama, in pixels (Lightroom's limit too); a longer one is scaled down.
pub const MAX_EDGE: f64 = 65_000.0;

/// The stitched panorama.
#[derive(Clone, Debug)]
pub struct PanoResult {
    /// Scene-linear pixels (same units as the frames, after exposure compensation).
    pub image: Rgb32f,
    /// Coverage (1 = image data, 0 = empty canvas).
    pub alpha: Plane,
    /// Auto-crop rectangle (normalised x, y, w, h), when requested.
    pub crop: Option<[f64; 4]>,
    /// The projection used (never `Auto`).
    pub projection: Projection,
    /// Indices (into the inputs) of the frames with recovered cameras in this panorama.
    pub used: Vec<usize>,
    /// Measurements for the first [`camera::MAX_PAIR_DIAGNOSTICS`] input pairs, including rejected pairs.
    pub pairs: Vec<camera::PairDiagnostic>,
    /// Cameras of the inputs (`None` = not used), in their full-resolution pixels, straightened.
    pub cameras: Vec<Option<Camera>>,
    /// Per-input exposure gains applied.
    pub gains: Vec<f64>,
    /// Bundle adjustment RMS reprojection error (pixels) before/after.
    pub rms_before: f64,
    pub rms: f64,
    /// Horizontal and vertical field of view (degrees).
    pub fov: (f64, f64),
    /// The panorama's size at the photos' own resolution (megapixels), before any limit.
    pub native_megapixels: f64,
    /// Output focal length and the surface coordinates of the canvas's top-left corner: canvas
    /// pixel (x, y) (before boundary warp) shows surface point (x + 0.5 + origin.0, y + 0.5 + origin.1).
    pub focal: f64,
    pub origin: (f64, f64),
    pub color: FrameColor,
    pub metadata: lightcraft_meta::Metadata,
    pub raw: bool,
    pub baseline_exposure: f64,
}

/// Shortest arc length (radians, in `0..=2π`) on S¹ covering finite `angles` (each in `[-π, π]`).
fn circular_span(angles: &mut Vec<f64>) -> f64 {
    angles.retain(|v| v.is_finite());
    angles.sort_by(f64::total_cmp);
    let (Some(&first), Some(&last)) = (angles.first(), angles.last()) else { return 0.0 };
    let tau = std::f64::consts::TAU;
    let mut max_gap = (first + tau) - last;
    for w in angles.windows(2) {
        max_gap = max_gap.max(w[1] - w[0]);
    }
    (tau - max_gap).clamp(0.0, tau)
}

/// Field of view (degrees) of the cameras' union, measured in the spherical projection.
fn fov(frames: &[Frame], cams: &[Option<Camera>]) -> (f64, f64) {
    let mut thetas = Vec::new();
    let (mut pmin, mut pmax) = (f64::INFINITY, f64::NEG_INFINITY);
    for (f, c) in frames.iter().zip(cams) {
        let Some(c) = c else { continue };
        for (x, y) in border(f.width(), f.height(), 16) {
            if let Some((t, p)) = Projection::Spherical.forward(c.ray(x, y), 1.0)
                && t.is_finite()
                && p.is_finite()
            {
                thetas.push(t);
                pmin = pmin.min(p);
                pmax = pmax.max(p);
            }
        }
    }
    if thetas.is_empty() {
        return (0.0, 0.0);
    }
    (circular_span(&mut thetas).to_degrees(), (pmax - pmin).to_degrees())
}

/// Points along an image's border.
fn border(w: usize, h: usize, per_edge: usize) -> Vec<(f64, f64)> {
    let (w, h) = (w as f64, h as f64);
    let mut v = Vec::new();
    for k in 0..=per_edge {
        let t = k as f64 / per_edge as f64;
        v.extend([(t * w, 0.0), (t * w, h), (0.0, t * h), (w, t * h)]);
    }
    v
}

/// Surface bounding box of every used image in `proj` (output focal `f`).
fn bounds(frames: &[Frame], cams: &[Option<Camera>], proj: Projection, f: f64) -> Option<(f64, f64, f64, f64)> {
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for (fr, c) in frames.iter().zip(cams) {
        let Some(c) = c else { continue };
        for (x, y) in border(fr.width(), fr.height(), 24) {
            let (u, v) = proj.forward(c.ray(x, y), f)?;
            if !u.is_finite() || !v.is_finite() {
                return None;
            }
            x0 = x0.min(u);
            y0 = y0.min(v);
            x1 = x1.max(u);
            y1 = y1.max(v);
        }
    }
    (x1 > x0 && y1 > y0 && (x1 - x0).is_finite() && (y1 - y0).is_finite()).then_some((x0, y0, x1, y1))
}

/// Lay out the registered cameras in `projection` and verify the canvas stays finite and bounded.
fn layout_bounds(frames: &[Frame], cams: &[Option<Camera>], projection: Projection, fmed: f64, fov: (f64, f64)) -> Result<(f64, f64, f64, f64)> {
    let bounds_err = || {
        let msg = match projection {
            Projection::Perspective => format!("the field of view ({:.0}°) is too wide for a perspective projection", fov.0),
            Projection::Cylindrical => {
                format!("the panorama geometry ({:.0}° × {:.0}°) could not be laid out in a cylindrical projection", fov.0, fov.1)
            }
            Projection::Spherical | Projection::Auto => {
                format!("the panorama geometry ({:.0}° × {:.0}°) could not be laid out in a spherical projection", fov.0, fov.1)
            }
        };
        MergeError::NoOverlap(msg)
    };
    let Some((bx0, by0, bx1, by1)) = bounds(frames, cams, projection, fmed) else { return Err(bounds_err()) };
    let area: f64 = frames.iter().zip(cams).filter(|(_, c)| c.is_some()).map(|(f, _)| (f.width() * f.height()) as f64).sum();
    let surface = (bx1 - bx0) * (by1 - by0);
    let max_area_ratio = if projection == Projection::Perspective { 12.0 } else { 20.0 };
    if !(surface > 0.0 && surface.is_finite()) || surface > max_area_ratio * area {
        return Err(bounds_err());
    }
    Ok((bx0, by0, bx1, by1))
}

/// The projection to draw in and its canvas. Auto takes the spherical one where the one it chose can't hold the photos:
/// tilted far up or down, they reach the pole that a cylinder draws endlessly far away.
fn lay_out(frames: &[Frame], cams: &[Option<Camera>], asked: Projection, fmed: f64, fov: (f64, f64)) -> Result<(Projection, (f64, f64, f64, f64))> {
    let projection = if asked == Projection::Auto { choose_projection(frames, cams) } else { asked };
    match layout_bounds(frames, cams, projection, fmed, fov) {
        Err(_) if asked == Projection::Auto && projection != Projection::Spherical => {
            Ok((Projection::Spherical, layout_bounds(frames, cams, Projection::Spherical, fmed, fov)?))
        }
        laid_out => Ok((projection, laid_out?)),
    }
}

/// Auto projection: perspective when the field of view is moderate and the rectilinear canvas
/// stays compact; cylindrical for wide but not tall panoramas; spherical otherwise.
pub fn choose_projection(frames: &[Frame], cams: &[Option<Camera>]) -> Projection {
    let (h, v) = fov(frames, cams);
    let area: f64 = frames.iter().zip(cams).filter(|(_, c)| c.is_some()).map(|(f, _)| (f.width() * f.height()) as f64).sum();
    let fmed = median(cams.iter().flatten().map(|c| c.f).collect());
    if h < 110.0
        && v < 110.0
        && let Some((x0, y0, x1, y1)) = bounds(frames, cams, Projection::Perspective, fmed)
        && (x1 - x0) * (y1 - y0) < 2.5 * area
    {
        return Projection::Perspective;
    }
    if v < 90.0 { Projection::Cylindrical } else { Projection::Spherical }
}

fn median(mut v: Vec<f64>) -> f64 {
    if v.is_empty() {
        return 1.0;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[v.len() / 2]
}

/// One image resampled onto its canvas tile.
struct Tile {
    x0: usize,
    y0: usize,
    w: usize,
    h: usize,
    rgb: Vec<[f32; 3]>,
    /// Feather weight (0 = outside the image).
    wgt: Vec<f32>,
}

/// Register the frames: cameras for the connected set.
pub fn register(frames: &[Frame], progress: &Progress) -> Result<(Vec<Option<Camera>>, f64, f64)> {
    let (cameras, before, after, _) = register_impl(frames, progress, false)?;
    Ok((cameras, before, after))
}

fn register_impl(frames: &[Frame], progress: &Progress, report_pairs: bool) -> Result<(Vec<Option<Camera>>, f64, f64, Vec<camera::PairDiagnostic>)> {
    let n = frames.len();
    let work: Vec<(crate::features::Features, f64)> = frames
        .par_iter()
        .map(|f| {
            let weights = crate::align::wb_luma_weights(f.wb_multipliers);
            let med = crate::align::median_luma_weighted(&f.image, f.clip, weights);
            let (p, s) = crate::align::work_image_weighted(&f.image, 0.18 / med.max(1e-6), 1000, weights);
            (crate::features::detect(&p, 1200), s)
        })
        .collect();
    check(progress, 0.2, "Matching")?;
    let feats: Vec<_> = work.iter().map(|(f, _)| f.clone()).collect();
    let scales: Vec<f64> = work.iter().map(|(_, s)| *s).collect();
    let (pairs, diagnostics) =
        if report_pairs { camera::match_pairs_with_diagnostics(&feats, &scales) } else { (camera::match_pairs(&feats, &scales), Vec::new()) };
    let ids = camera::largest_component(n, &pairs);
    if ids.len() < 2 {
        return Err(MergeError::NoOverlap("could not align at least two photos for a panorama".into()));
    }
    check(progress, 0.3, "Aligning")?;
    // focal length: EXIF 35 mm equivalent, else the homographies, else ~50° horizontal
    let sizes: Vec<(usize, usize)> = frames.iter().map(|f| (f.width(), f.height())).collect();
    let mut fs = Vec::new();
    for p in &pairs {
        if !(ids.contains(&p.i) && ids.contains(&p.j)) {
            continue;
        }
        let ci = (sizes[p.i].0 as f64 / 2.0, sizes[p.i].1 as f64 / 2.0);
        let cj = (sizes[p.j].0 as f64 / 2.0, sizes[p.j].1 as f64 / 2.0);
        let ti = lightcraft_geom::Homography([1.0, 0.0, ci.0, 0.0, 1.0, ci.1, 0.0, 0.0, 1.0]);
        let tj = lightcraft_geom::Homography([1.0, 0.0, -cj.0, 0.0, 1.0, -cj.1, 0.0, 0.0, 1.0]);
        let hc = tj.mul(&p.h).mul(&ti);
        if let (Some(a), Some(b)) = camera::focals_from_homography(&hc) {
            fs.push((a * b).sqrt());
        }
    }
    let long = sizes[ids[0]].0.max(sizes[ids[0]].1) as f64;
    let exif_f = exif_focal(&frames[ids[0]]);
    let hom_f = (!fs.is_empty()).then(|| median(fs.clone())).filter(|f| *f > 0.1 * long && *f < 20.0 * long);
    let f0 = exif_f.or(hom_f).unwrap_or(long * 1.07);
    let cams = camera::initial_cameras(&ids, &sizes, &pairs, f0);
    let anchor = ids.iter().copied().find(|&i| cams[i].is_some()).unwrap_or(ids[0]);
    check(progress, 0.35, "Aligning")?;
    let adj = camera::bundle_adjust(&cams, &pairs, anchor, 60);
    let mut cams = adj.cameras;
    camera::straighten(&mut cams);
    validate_registration(&sizes, &cams, adj.rms)?;
    Ok((cams, adj.rms_before, adj.rms, diagnostics))
}

/// Reject failed bundle adjustments before projecting: non-finite or excessive reprojection RMS,
/// fewer than two posed cameras, or unphysical focal lengths / non-orthonormal rotations.
fn validate_registration(sizes: &[(usize, usize)], cams: &[Option<Camera>], rms: f64) -> Result<()> {
    let posed: Vec<usize> = cams.iter().enumerate().filter_map(|(i, c)| c.is_some().then_some(i)).collect();
    if posed.len() < 2 {
        return Err(MergeError::NoOverlap("could not align at least two photos for a panorama".into()));
    }
    let long_max = posed.iter().map(|&i| sizes[i].0.max(sizes[i].1) as f64).fold(0.0, f64::max);
    let max_rms = (0.03 * long_max).max(10.0);
    if !rms.is_finite() || rms > max_rms {
        return Err(MergeError::NoOverlap("could not align the photos cleanly into a panorama".into()));
    }
    let cameras_sane = posed.iter().all(|&i| {
        let Some(c) = cams[i] else { return false };
        let long_i = sizes[i].0.max(sizes[i].1) as f64;
        let f_ok = c.f.is_finite() && c.f > 0.0 && (long_i <= 0.0 || (0.05 * long_i..=25.0 * long_i).contains(&c.f));
        let r_ok = c.r.iter().flatten().all(|v| v.is_finite()) && (linalg::det3(&c.r) - 1.0).abs() < 1e-2;
        f_ok && r_ok
    });
    if !cameras_sane {
        return Err(MergeError::NoOverlap("could not recover consistent camera orientations for a panorama".into()));
    }
    Ok(())
}

/// A frame's focal length in pixels, from EXIF's 35 mm equivalent.
fn exif_focal(frame: &Frame) -> Option<f64> {
    let long = frame.width().max(frame.height()) as f64;
    frame.metadata.focal_length_35mm.filter(|v| *v > 1.0).map(|f35| f35 / 36.0 * long)
}

/// Stitch `frames` (oriented, linear) into a panorama.
pub fn stitch(frames: Vec<Frame>, opts: &PanoOptions, progress: &Progress) -> Result<PanoResult> {
    stitch_with(frames, opts, progress, &|_| Ok(()))
}

/// [`stitch`], asking `canvas` before the photos are projected whether the panorama may be made:
/// it gets the panorama's size at the photos' own resolution, within the longest-edge limit and
/// before any size limit (megapixels), known only once the canvas is laid out (overlapping photos
/// make it smaller than the sum of their pixels). An `Err` from it is returned as
/// [`MergeError::Refused`], and nothing is projected.
pub fn stitch_with(
    frames: Vec<Frame>,
    opts: &PanoOptions,
    progress: &Progress,
    canvas: &dyn Fn(f64) -> std::result::Result<(), String>,
) -> Result<PanoResult> {
    stitch_with_registered(frames, opts, progress, &|mp, _| canvas(mp))
}

/// [`stitch_with`], also reporting the indices of the frames registered on the canvas.
pub fn stitch_with_registered(
    mut frames: Vec<Frame>,
    opts: &PanoOptions,
    progress: &Progress,
    canvas: &dyn Fn(f64, &[usize]) -> std::result::Result<(), String>,
) -> Result<PanoResult> {
    let n = frames.len();
    if n < 2 {
        return Err(MergeError::TooFew(n, 2));
    }
    if n > MAX_FRAMES {
        return Err(MergeError::TooMany(n, MAX_FRAMES));
    }
    check(progress, 0.01, "Finding features")?;
    let (cams, rms_before, rms, pairs) = register_impl(&frames, progress, true)?;
    let used: Vec<usize> = (0..n).filter(|&i| cams[i].is_some()).collect();
    let fov = fov(&frames, &cams);
    let fmed = median(used.iter().filter_map(|&i| cams[i].map(|c| c.f)).collect());
    let (projection, (bx0, by0, bx1, by1)) = lay_out(&frames, &cams, opts.projection, fmed, fov)?;
    // output scale: native resolution, limited to max_megapixels and the longest edge
    let max_px = if opts.max_megapixels.is_nan() { MAX_MEGAPIXELS } else { opts.max_megapixels.clamp(MIN_MEGAPIXELS, MAX_MEGAPIXELS) } * 1e6;
    let surface = (bx1 - bx0) * (by1 - by0);
    // Bundle adjustment fits the focal length freely, and a few wide frames can settle it below the
    // lens's: the canvas, sized from it, then holds fewer pixels than the photos do. The lens's own
    // focal length, where EXIF gives it, sets the native scale instead: a canvas pixel at the centre
    // of a frame is then one pixel of the photo, and nothing is upsampled past that.
    let lens = used.iter().filter_map(|&i| exif_focal(&frames[i])).fold(0.0, f64::max);
    let native = if fmed > 0.0 { (lens / fmed).max(1.0) } else { 1.0 };
    let own = (MAX_EDGE / (bx1 - bx0).max(by1 - by0)).min(native);
    canvas(surface * own * own / 1e6, &used).map_err(MergeError::Refused)?;
    let s = (max_px / surface).sqrt().min(own);
    let f_out = fmed * s;
    let (ox, oy) = (bx0 * s, by0 * s);
    let (cw, ch) = (((bx1 - bx0) * s).ceil() as usize + 1, ((by1 - by0) * s).ceil() as usize + 1);
    let levels = ((cw.min(ch) as f64).log2() - 3.0).floor().clamp(1.0, 7.0) as usize;
    let unit = 1usize << levels;
    let (pw, ph) = (cw.div_ceil(unit) * unit, ch.div_ceil(unit) * unit);
    check(progress, 0.45, "Projecting")?;

    // exposure from EXIF relative to the first used frame
    let ev0 = frames[used[0]].exposure;
    let mut gains: Vec<f64> = (0..n)
        .map(|i| match (frames[i].exposure, ev0) {
            (Some(e), Some(e0)) => 2f64.powf(e0 - e),
            _ => 1.0,
        })
        .collect();

    // resample every used frame onto its tile
    let mut tiles: Vec<Option<Tile>> = (0..n)
        .into_par_iter()
        .map(|i| {
            let c = cams[i]?;
            let fr = &frames[i];
            let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
            for (x, y) in border(fr.width(), fr.height(), 32) {
                let (u, v) = projection.forward(c.ray(x, y), f_out)?;
                x0 = x0.min(u - ox);
                y0 = y0.min(v - oy);
                x1 = x1.max(u - ox);
                y1 = y1.max(v - oy);
            }
            let pad = 2.0 * unit as f64;
            let tx0 = (((x0 - pad).max(0.0) as usize) / unit) * unit;
            let ty0 = (((y0 - pad).max(0.0) as usize) / unit) * unit;
            let tx1 = (((x1 + pad).max(0.0) as usize).min(pw)).div_ceil(unit) * unit;
            let ty1 = (((y1 + pad).max(0.0) as usize).min(ph)).div_ceil(unit) * unit;
            let (tw, th) = (tx1.min(pw).saturating_sub(tx0), ty1.min(ph).saturating_sub(ty0));
            if tw == 0 || th == 0 {
                return None;
            }
            let (fw, fh) = (fr.width() as f64, fr.height() as f64);
            let mut rgb = vec![[0f32; 3]; tw * th];
            let mut wgt = vec![0f32; tw * th];
            rgb.par_chunks_mut(tw).zip(wgt.par_chunks_mut(tw)).enumerate().for_each(|(ty, (row, wrow))| {
                let v = (ty0 + ty) as f64 + 0.5 + oy;
                for tx in 0..tw {
                    let u = (tx0 + tx) as f64 + 0.5 + ox;
                    let d = projection.inverse(u, v, f_out);
                    let Some((px, py)) = c.project(d) else { continue };
                    if px < 0.0 || py < 0.0 || px > fw || py > fh {
                        continue;
                    }
                    let wx = 1.0 - (2.0 * px / fw - 1.0).abs();
                    let wy = 1.0 - (2.0 * py / fh - 1.0).abs();
                    let w = (wx * wy).max(1e-6) as f32;
                    row[tx] = fr.image.sample_lanczos3(px as f32, py as f32);
                    wrow[tx] = w;
                }
            });
            Some(Tile { x0: tx0, y0: ty0, w: tw, h: th, rgb, wgt })
        })
        .collect();
    check(progress, 0.6, "Exposure compensation")?;
    compensate_gains(&tiles, &mut gains, &frames);
    // the tiles hold every pixel the blend needs: the frames' own go now, before the blend
    // takes its memory (12 bytes a pixel of every photo: 3 GB for five 51 MP frames)
    for f in &mut frames {
        f.image = Rgb32f::new(0, 0);
    }

    // seams: label = max feather weight
    let mut best = vec![0f32; pw * ph];
    let mut label = vec![u16::MAX; pw * ph];
    for (i, t) in tiles.iter().enumerate() {
        let Some(t) = t else { continue };
        let rows = t.y0 * pw..(t.y0 + t.h) * pw;
        best[rows.clone()].par_chunks_mut(pw).zip(label[rows].par_chunks_mut(pw)).enumerate().for_each(|(ty, (best, label))| {
            for tx in 0..t.w {
                let x = t.x0 + tx;
                let weight = t.wgt[ty * t.w + tx];
                if weight > best[x] {
                    best[x] = weight;
                    label[x] = i as u16;
                }
            }
        });
    }
    drop(best); // only the labels are read from here on
    check(progress, 0.7, "Blending")?;
    let mut blender = Blender::new(pw, ph, levels);
    for i in 0..tiles.len() {
        // the weights become the fill weights in place; only the other tiles' colours are read below
        let Some(mut wgt) = tiles[i].as_mut().map(|t| std::mem::take(&mut t.wgt)) else { continue };
        let Some(t) = &tiles[i] else { continue };
        let g = gains[i] as f32;
        let mut vals = Buf::new(t.w, t.h, 3);
        let mut mask = Buf::new(t.w, t.h, 1);
        vals.data.par_chunks_mut(t.w * 3).zip(mask.data.par_chunks_mut(t.w)).zip(wgt.par_chunks_mut(t.w)).enumerate().for_each(
            |(ty, ((values, mask), wgt))| {
                for tx in 0..t.w {
                    let (x, y) = (t.x0 + tx, t.y0 + ty);
                    let l = label[y * pw + x];
                    // outside its frame, a tile takes the seam owner's value rather than its own push-pull
                    // fill: near a seam both pyramids then hold the same picture and their bands cancel
                    // instead of overshooting brighter than every input
                    let src = if wgt[tx] > 0.0 {
                        Some((t.rgb[ty * t.w + tx], g))
                    } else if let Some(Some(o)) = tiles.get(l as usize)
                        && x >= o.x0
                        && y >= o.y0
                        && x < o.x0 + o.w
                        && y < o.y0 + o.h
                    {
                        wgt[tx] = 1.0;
                        Some((o.rgb[(y - o.y0) * o.w + x - o.x0], gains[l as usize] as f32))
                    } else {
                        None
                    };
                    if let Some((p, g)) = src {
                        for c in 0..3 {
                            values[tx * 3 + c] = (p[c] * g).max(1e-6).ln();
                        }
                    }
                    if l == i as u16 {
                        mask[tx] = 1.0;
                    }
                }
            },
        );
        push_pull(&mut vals, &wgt);
        blender.add(t.x0, t.y0, vals, mask);
        check(progress, 0.7 + 0.2 * (i + 1) as f32 / n as f32, "Blending")?;
    }
    drop(tiles);
    let out = blender.finish();
    let mut image = Rgb32f::new(cw, ch);
    let mut alpha = Plane::new(cw, ch);
    image.data.par_chunks_mut(cw).zip(alpha.data.par_chunks_mut(cw)).enumerate().for_each(|(y, (row, alpha))| {
        for x in 0..cw {
            let k = y * pw + x;
            if label[k] != u16::MAX {
                row[x] = [0, 1, 2].map(|c| out.data[k * 3 + c].exp());
                alpha[x] = 1.0;
            }
        }
    });
    check(progress, 0.92, "Finishing")?;
    let (mut image, alpha) = finish::boundary_warp(image, alpha, opts.boundary_warp / 100.0);
    let crop = if opts.auto_crop {
        finish::auto_crop(&alpha).map(|(x, y, w, h)| [x as f64 / cw as f64, y as f64 / ch as f64, w as f64 / cw as f64, h as f64 / ch as f64])
    } else {
        None
    };
    if opts.fill_edges {
        image = finish::fill_edges(&image, &alpha);
    }
    let r = &frames[used[0]];
    // the panorama's white balance is the median of the frames that are in it, not whichever frame came first
    let mut color = r.color.clone();
    if let Some(multipliers) = consensus_multipliers(used.iter().filter_map(|&i| frames.get(i))) {
        color.set_as_shot_multipliers(multipliers);
    }
    Ok(PanoResult {
        image,
        alpha,
        crop,
        projection,
        used,
        pairs,
        cameras: cams,
        gains,
        rms_before,
        rms,
        fov,
        native_megapixels: surface * native * native / 1e6,
        focal: f_out,
        origin: (ox, oy),
        color,
        metadata: r.metadata.clone(),
        raw: r.raw,
        baseline_exposure: r.baseline_exposure,
    })
}

/// Gain compensation (Brown & Lowe §6): minimise
/// Σᵢⱼ Nᵢⱼ [ (gᵢ Īᵢⱼ − gⱼ Īⱼᵢ)² / σN² + (1 − gᵢ/g⁰ᵢ)² / σg² ] over the overlaps, with intensities
/// relative to the mean overlap level (σN = 0.1; σg = 1, a weak prior that only fixes the overall
/// level) and `g⁰` the EXIF-based gains.
fn compensate_gains(tiles: &[Option<Tile>], gains: &mut [f64], frames: &[Frame]) {
    let n = tiles.len();
    let lum = |p: [f32; 3]| 0.25 * p[0] as f64 + 0.6 * p[1] as f64 + 0.15 * p[2] as f64;
    let mut nij = vec![0f64; n * n];
    let mut iij = vec![0f64; n * n];
    for i in 0..n {
        let Some(a) = &tiles[i] else { continue };
        for j in 0..n {
            let Some(b) = tiles[j].as_ref().filter(|_| i != j) else { continue };
            let (x0, y0) = (a.x0.max(b.x0), a.y0.max(b.y0));
            let (x1, y1) = ((a.x0 + a.w).min(b.x0 + b.w), (a.y0 + a.h).min(b.y0 + b.h));
            let (mut cnt, mut sum) = (0usize, 0f64);
            for y in (y0..y1).step_by(2) {
                for x in (x0..x1).step_by(2) {
                    let ka = (y - a.y0) * a.w + x - a.x0;
                    let kb = (y - b.y0) * b.w + x - b.x0;
                    if a.wgt[ka] > 0.0 && b.wgt[kb] > 0.0 {
                        let pa = a.rgb[ka];
                        if pa.iter().any(|v| *v >= frames[i].clip * 0.95) || b.rgb[kb].iter().any(|v| *v >= frames[j].clip * 0.95) {
                            continue;
                        }
                        cnt += 1;
                        sum += lum(pa);
                    }
                }
            }
            if cnt > 50 {
                nij[i * n + j] = cnt as f64;
                iij[i * n + j] = sum / cnt as f64;
            }
        }
    }
    let total: f64 = nij.iter().sum();
    if total <= 0.0 {
        return;
    }
    let mean = (0..n * n).map(|k| nij[k] * iij[k] * gains[k / n]).sum::<f64>() / total;
    if mean <= 0.0 {
        return;
    }
    let (sn, sg) = (0.1f64, 1.0f64);
    let g0: Vec<f64> = gains.to_vec();
    let mut a = vec![0f64; n * n];
    let mut b = vec![0f64; n];
    for i in 0..n {
        if tiles[i].is_none() {
            a[i * n + i] = 1.0;
            b[i] = g0[i];
            continue;
        }
        for j in 0..n {
            let nn = nij[i * n + j];
            if nn <= 0.0 || nij[j * n + i] <= 0.0 {
                continue;
            }
            let (ii, ij) = (iij[i * n + j] / mean, iij[j * n + i] / mean);
            // d/dgᵢ of Nᵢⱼ (gᵢ Iᵢⱼ − gⱼ Iⱼᵢ)²/σN² (both orderings of the pair are in the sum)
            a[i * n + i] += 2.0 * nn * ii * ii / (sn * sn);
            a[i * n + j] -= 2.0 * nn * ii * ij / (sn * sn);
            a[i * n + i] += 2.0 * nn / (sg * sg * g0[i] * g0[i]);
            b[i] += 2.0 * nn / (sg * sg * g0[i]);
        }
        if a[i * n + i] == 0.0 {
            a[i * n + i] = 1.0;
            b[i] = g0[i];
        }
    }
    if let Some(g) = linalg::solve(a, b, n)
        && g.iter().all(|v| v.is_finite() && *v > 0.0)
    {
        gains.copy_from_slice(&g);
    }
}

#[cfg(test)]
mod tests {
    use lightcraft_raster::Rgb32f;

    use super::{Camera, Frame, MergeError, Projection, choose_projection, fov, lay_out, layout_bounds, linalg};

    fn blank_frame(w: usize, h: usize) -> Frame {
        Frame::from_linear_rec2020(Rgb32f::new(w, h), None)
    }

    fn camera_at(w: usize, h: usize, f: f64, yaw_deg: f64, pitch_deg: f64) -> Camera {
        let ry = linalg::rodrigues([0.0, yaw_deg.to_radians(), 0.0]);
        let rx = linalg::rodrigues([pitch_deg.to_radians(), 0.0, 0.0]);
        Camera { f, r: linalg::transpose3(&linalg::mul3(&ry, &rx)), cx: w as f64 / 2.0, cy: h as f64 / 2.0 }
    }

    #[test]
    fn fov_across_antimeridian_reports_true_shortest_arc() {
        let (w, h) = (400, 300);
        // Each frame spans 20° horizontally; placed at +170° and -170° they cover +160°..+180° and -180°..-160° (40° total).
        let f = (w as f64 / 2.0) / 10.0f64.to_radians().tan();
        let frames = [blank_frame(w, h), blank_frame(w, h)];
        let straddling = [Some(camera_at(w, h, f, 170.0, 0.0)), Some(camera_at(w, h, f, -170.0, 0.0))];
        let (hfov, _) = fov(&frames, &straddling);
        assert!((hfov - 40.0).abs() < 1.0, "expected ~40° across ±180°, got {hfov:.2}°");

        let centred = [Some(camera_at(w, h, f, -10.0, 0.0)), Some(camera_at(w, h, f, 10.0, 0.0))];
        let (hfov_centred, _) = fov(&frames, &centred);
        assert!((hfov - hfov_centred).abs() < 0.1, "horizontal FOV should be rotation-invariant: {hfov:.2}° vs {hfov_centred:.2}°");
    }

    /// Three 16 mm frames side by side, tilted up towards the sky.
    #[test]
    fn auto_lays_out_steeply_tilted_photos_in_the_projection_that_holds_them() {
        let (w, h) = (360, 240);
        let f = 160.0;
        let frames = [blank_frame(w, h), blank_frame(w, h), blank_frame(w, h)];
        let cams = [-40.0, 0.0, 40.0].map(|yaw| Some(camera_at(w, h, f, yaw, 53.0)));
        let fov = fov(&frames, &cams);
        assert_eq!(choose_projection(&frames, &cams), Projection::Cylindrical, "the case needs a wrong first choice: {fov:?}");
        assert!(layout_bounds(&frames, &cams, Projection::Cylindrical, f, fov).is_err());
        assert_eq!(lay_out(&frames, &cams, Projection::Auto, f, fov).unwrap().0, Projection::Spherical);
        assert!(lay_out(&frames, &cams, Projection::Cylindrical, f, fov).is_err(), "a projection that was asked for is kept");
    }

    #[test]
    fn non_perspective_bounds_failure_does_not_report_perspective() {
        let (w, h) = (400, 300);
        let frames = [blank_frame(w, h), blank_frame(w, h)];

        // Cylindrical pole hit: with f = h / 2 = 150 and pitch = 45°, border point (w/2, 0) maps to world (0, -√2, 0) -> bounds() is None.
        let pole_cams = [Some(camera_at(w, h, 150.0, 0.0, 45.0)), Some(camera_at(w, h, 150.0, 15.0, 45.0))];
        let pole_fov = fov(&frames, &pole_cams);
        let err = layout_bounds(&frames, &pole_cams, Projection::Cylindrical, 150.0, pole_fov).unwrap_err();
        let MergeError::NoOverlap(msg) = err else { panic!("expected NoOverlap, got {err:?}") };
        assert!(!msg.to_lowercase().contains("perspective"), "cylindrical error must not say perspective: {msg}");
        assert!(msg.to_lowercase().contains("cylindrical"), "expected cylindrical in error: {msg}");

        // Cylindrical near-pole blow-up: bounds() is finite but surface explodes far beyond 20× input area.
        let near_pole = [Some(camera_at(w, h, 150.0, 0.0, 44.99)), Some(camera_at(w, h, 150.0, 15.0, 44.99))];
        let near_fov = fov(&frames, &near_pole);
        let err = layout_bounds(&frames, &near_pole, Projection::Cylindrical, 150.0, near_fov).unwrap_err();
        let MergeError::NoOverlap(msg) = err else { panic!("expected NoOverlap, got {err:?}") };
        assert!(!msg.to_lowercase().contains("perspective"), "cylindrical blow-up must not say perspective: {msg}");

        // Spherical wrap-around blow-up: two narrow telephoto frames straddling ±180° blow up the equirectangular canvas.
        let wrap_cams = [Some(camera_at(w, h, 4000.0, 175.0, -10.0)), Some(camera_at(w, h, 4000.0, -175.0, 10.0))];
        let wrap_fov = fov(&frames, &wrap_cams);
        let err = layout_bounds(&frames, &wrap_cams, Projection::Spherical, 4000.0, wrap_fov).unwrap_err();
        let MergeError::NoOverlap(msg) = err else { panic!("expected NoOverlap, got {err:?}") };
        assert!(!msg.to_lowercase().contains("perspective"), "spherical blow-up must not say perspective: {msg}");
        assert!(msg.to_lowercase().contains("spherical"), "expected spherical in error: {msg}");

        // Perspective too-wide still reports perspective, and a normal 180° cylindrical/spherical layout passes.
        let wide_cams = [Some(camera_at(w, h, 400.0, -60.0, 0.0)), Some(camera_at(w, h, 400.0, 60.0, 0.0))];
        let wide_fov = fov(&frames, &wide_cams);
        let err = layout_bounds(&frames, &wide_cams, Projection::Perspective, 400.0, wide_fov).unwrap_err();
        let MergeError::NoOverlap(msg) = err else { panic!("expected NoOverlap, got {err:?}") };
        assert!(msg.to_lowercase().contains("perspective"), "expected perspective in error: {msg}");

        let ok_frames: Vec<Frame> = (0..5).map(|_| blank_frame(w, h)).collect();
        let ok_cams: Vec<Option<Camera>> = [-60.0, -30.0, 0.0, 30.0, 60.0].into_iter().map(|y| Some(camera_at(w, h, 350.0, y, 0.0))).collect();
        let ok_fov = fov(&ok_frames, &ok_cams);
        assert!(layout_bounds(&ok_frames, &ok_cams, Projection::Cylindrical, 350.0, ok_fov).is_ok());
        assert!(layout_bounds(&ok_frames, &ok_cams, Projection::Spherical, 350.0, ok_fov).is_ok());
    }
}
