//! Panorama registration: pairwise matching → camera rotations and focal lengths.
//!
//! After M. Brown & D. G. Lowe, "Automatic Panoramic Image Stitching using Invariant Features"
//! (IJCV 2007):
//! - with more than seven images, only the best candidate pairs (six partners per image, found
//!   from matches among a few hundred spread-out features, plus consecutive images) are matched
//!   in full; the rest are skipped;
//! - pairwise feature matches verified with a RANSAC homography; a pair is accepted when the
//!   inliers explain enough of the matches (`nᵢ > 8 + 0.3·n_f`);
//! - the largest connected set of images is kept;
//! - focal length initialised from the homographies (Szeliski & Shum 1997 relations, derived here
//!   from the orthonormality of `K₁⁻¹ H K₀`), rotations by chaining the pairwise rotations along a
//!   maximum spanning tree (most inliers first);
//! - bundle adjustment of every camera's rotation and focal length (Levenberg–Marquardt on the
//!   symmetric reprojection error, Huber-weighted, with a numeric Jacobian per match);
//! - automatic straightening: the world "up" is the direction most perpendicular to every
//!   camera's x axis.

use lightcraft_geom::{Homography, Point};
use rayon::prelude::*;

use crate::features::{self, Features};
use crate::linalg::{self, M3};
use crate::ransac::{self, Model};

/// A pinhole camera: `u = f · (R d)ₓᵧ / (R d)_z + c` for a world direction `d`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    /// Focal length (pixels of the image it belongs to).
    pub f: f64,
    /// World → camera rotation.
    pub r: M3,
    pub cx: f64,
    pub cy: f64,
}

impl Camera {
    /// World direction of image pixel `(x, y)`.
    #[inline]
    pub fn ray(&self, x: f64, y: f64) -> [f64; 3] {
        let d = [(x - self.cx) / self.f, (y - self.cy) / self.f, 1.0];
        linalg::apply3(&linalg::transpose3(&self.r), d)
    }
    /// Image pixel of world direction `d` (`None` behind the camera).
    #[inline]
    pub fn project(&self, d: [f64; 3]) -> Option<(f64, f64)> {
        let p = linalg::apply3(&self.r, d);
        (p[2] > 1e-9).then(|| (self.f * p[0] / p[2] + self.cx, self.f * p[1] / p[2] + self.cy))
    }
}

/// Verified matches between two images (full-resolution pixel coordinates).
#[derive(Clone, Debug)]
pub struct PairMatch {
    pub i: usize,
    pub j: usize,
    /// Maps image `i` pixels to image `j` pixels.
    pub h: Homography,
    pub pts: Vec<(Point, Point)>,
    /// Coarsest pyramid level of the two features of each match (finer = more precise).
    pub levels: Vec<u8>,
}

/// Why a pair did or did not pass registration verification. This is not a scene diagnosis.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PairStatus {
    InsufficientMatches,
    NoModel,
    Rejected,
    Accepted,
    /// Not compared in full because other photos ranked higher for both frames. `matches` counts
    /// the matches among the `SHORTLIST_FEATURES` most spread features of each frame only.
    NotShortlisted,
}

/// Verification measurements at the working resolution (long edge at most 1000 pixels).
#[derive(Clone, Debug, serde::Serialize)]
pub struct PairDiagnostic {
    pub i: usize,
    pub j: usize,
    pub matches: usize,
    /// Unknown when RANSAC could not return a model with at least 12 inliers.
    pub inliers: Option<usize>,
    pub status: PairStatus,
}

/// Maximum pair records returned with a stitch. Full measurements are available in debug logs.
pub const MAX_PAIR_DIAGNOSTICS: usize = 1024;

/// Features per frame (the most widely spread ones) compared when ranking candidate pairs.
const SHORTLIST_FEATURES: usize = 300;
/// Best-scoring partners each frame keeps for full matching (Brown & Lowe's m = 6).
const SHORTLIST_PARTNERS: usize = 6;

/// The pairs to match in full, and the coarse scores that chose them.
struct Selection {
    /// Pairs `(i, j)` with `i < j` to compare in full, sorted.
    compare: Vec<(usize, usize)>,
    /// `(i, j, matches among the SHORTLIST_FEATURES most spread features)` for pairs with at least one
    /// match, sorted by `(i, j)`; empty when every pair is compared.
    scores: Vec<(usize, usize, usize)>,
    /// Whether some pairs may have been left out.
    shortlisted: bool,
}

/// Choose the pairs worth a full comparison. Up to `SHORTLIST_PARTNERS + 1` frames are all
/// compared. Beyond that every pair is scored on a cheap, evenly spread subset of its features
/// ([`features::spread_subset`]), each frame keeps its best
/// partners, and consecutive frames are always kept because photos are usually shot in sequence.
fn select_pairs(feats: &[Features]) -> Selection {
    let n = feats.len();
    if n <= SHORTLIST_PARTNERS + 1 {
        let compare = (0..n).flat_map(|i| ((i + 1)..n).map(move |j| (i, j))).collect();
        return Selection { compare, scores: Vec::new(), shortlisted: false };
    }
    // (chosen by suppression radius rather than taken as a prefix: a frame with few candidate
    // features keeps them strongest first, and its strongest could all sit in one corner)
    let subsets: Vec<Features> = feats
        .iter()
        .map(|f| {
            let n = f.points.len().min(f.desc.len());
            let keep = features::spread_subset(f.points.get(..n).unwrap_or(&[]), SHORTLIST_FEATURES);
            Features {
                points: keep.iter().filter_map(|&i| f.points.get(i).copied()).collect(),
                desc: keep.iter().filter_map(|&i| f.desc.get(i).copied()).collect(),
            }
        })
        .collect();
    // generated lazily so frames with no features need no quadratic storage
    let mut scores: Vec<(usize, usize, usize)> = input_pairs(n)
        .filter_map(|(i, j)| {
            let score = features::match_features(&subsets[i], &subsets[j], 0.8).len();
            (score > 0).then_some((i, j, score))
        })
        .collect();
    scores.sort_unstable_by_key(|&(i, j, _)| (i, j));
    let mut partners: Vec<Vec<(usize, usize)>> = vec![Vec::new(); n];
    for &(i, j, score) in &scores {
        partners[i].push((score, j));
        partners[j].push((score, i));
    }
    let mut compare: Vec<(usize, usize)> = (1..n).map(|j| (j - 1, j)).collect();
    for (i, list) in partners.iter_mut().enumerate() {
        list.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        compare.extend(list.iter().take(SHORTLIST_PARTNERS).map(|&(_, k)| (i.min(k), i.max(k))));
    }
    compare.sort_unstable();
    compare.dedup();
    Selection { compare, scores, shortlisted: true }
}

/// Generate pairs lazily so comparing frames with no usable features needs no quadratic storage.
fn input_pairs(n: usize) -> impl ParallelIterator<Item = (usize, usize)> {
    (0..n).into_par_iter().flat_map_iter(move |i| ((i + 1)..n).map(move |j| (i, j)))
}

/// Match the likely overlapping pairs of images (every pair for up to seven images).
/// `feats[k]` are in work coordinates scaled by `scales[k]`.
pub fn match_pairs(feats: &[Features], scales: &[f64]) -> Vec<PairMatch> {
    let selection = select_pairs(feats);
    let mut pairs: Vec<_> = selection.compare.par_iter().filter_map(|&(i, j)| match_pair(feats, scales, i, j, |_, _, _| {})).collect();
    pairs.sort_unstable_by_key(|p| (p.i, p.j));
    pairs
}

/// Position of pair `(i, j)`, `i < j`, in input order among the `n(n-1)/2` pairs.
fn input_index(n: usize, i: usize, j: usize) -> usize {
    // The preceding rows have n-1, n-2, …, n-i pairs.
    let preceding = i.saturating_mul(n - 1).saturating_sub(i * i.saturating_sub(1) / 2);
    preceding.saturating_add(j - i - 1)
}

/// As [`match_pairs`], with a record for each of the first [`MAX_PAIR_DIAGNOSTICS`] pairs in input
/// order. Pairs that were not compared in full are recorded as [`PairStatus::NotShortlisted`].
/// Further outcomes appear only in the debug log.
pub fn match_pairs_with_diagnostics(feats: &[Features], scales: &[f64]) -> (Vec<PairMatch>, Vec<PairDiagnostic>) {
    let n = feats.len();
    let selection = select_pairs(feats);
    let (mut pairs, mut diagnostics) = selection
        .compare
        .par_iter()
        .fold(
            || (Vec::new(), Vec::new()),
            |(mut pairs, mut diagnostics), &(i, j)| {
                pairs.extend(match_pair(feats, scales, i, j, |matches, inliers, status| {
                    log::debug!("panorama pair {i}-{j}: matches={matches}, inliers={inliers:?}, status={status:?}");
                    // A row with i >= the cap cannot contribute because each preceding row has a pair.
                    if i < MAX_PAIR_DIAGNOSTICS && input_index(n, i, j) < MAX_PAIR_DIAGNOSTICS {
                        diagnostics.push(PairDiagnostic { i, j, matches, inliers, status });
                    }
                }));
                (pairs, diagnostics)
            },
        )
        .reduce(
            || (Vec::new(), Vec::new()),
            |(mut pairs, mut diagnostics), (right_pairs, right_diagnostics)| {
                pairs.extend(right_pairs);
                diagnostics.extend(right_diagnostics);
                (pairs, diagnostics)
            },
        );
    if selection.shortlisted {
        for (i, j) in (0..n).flat_map(|i| ((i + 1)..n).map(move |j| (i, j))) {
            if selection.compare.binary_search(&(i, j)).is_ok() {
                continue;
            }
            let matches = selection.scores.binary_search_by_key(&(i, j), |&(a, b, _)| (a, b)).map_or(0, |k| selection.scores[k].2);
            log::debug!("panorama pair {i}-{j}: matches={matches}, status={:?}", PairStatus::NotShortlisted);
            if input_index(n, i, j) < MAX_PAIR_DIAGNOSTICS {
                diagnostics.push(PairDiagnostic { i, j, matches, inliers: None, status: PairStatus::NotShortlisted });
            }
        }
    }
    pairs.sort_unstable_by_key(|p| (p.i, p.j));
    diagnostics.sort_unstable_by_key(|d| (d.i, d.j));
    (pairs, diagnostics)
}

fn match_pair(feats: &[Features], scales: &[f64], i: usize, j: usize, report: impl FnOnce(usize, Option<usize>, PairStatus)) -> Option<PairMatch> {
    let m = features::match_features(&feats[i], &feats[j], 0.8);
    if m.len() < 12 {
        report(m.len(), None, PairStatus::InsufficientMatches);
        return None;
    }
    let a: Vec<Point> = m.iter().map(|(p, _)| Point::new(feats[i].points[*p].x as f64, feats[i].points[*p].y as f64)).collect();
    let b: Vec<Point> = m.iter().map(|(_, q)| Point::new(feats[j].points[*q].x as f64, feats[j].points[*q].y as f64)).collect();
    let Some(fit) = ransac::ransac(Model::Homography, &a, &b, 3.0, 12, (i * 1000 + j) as u64) else {
        report(m.len(), None, PairStatus::NoModel);
        return None;
    };
    let inliers = fit.inliers.len();
    // Brown & Lowe's probabilistic verification. Issue #1765 demonstrates false
    // negatives here, but lowering only the slope also admits coherent wrong matches.
    if (inliers as f64) <= 8.0 + 0.3 * m.len() as f64 {
        report(m.len(), Some(inliers), PairStatus::Rejected);
        return None;
    }
    let plausible_fwd = point_bounds(fit.inliers.iter().map(|&k| a[k])).is_some_and(|box_i| homography_plausible(&fit.h, box_i));
    let plausible_inv =
        point_bounds(fit.inliers.iter().map(|&k| b[k])).is_some_and(|box_j| fit.h.inverse().is_some_and(|inv| homography_plausible(&inv, box_j)));
    if !(plausible_fwd && plausible_inv) {
        report(m.len(), Some(inliers), PairStatus::Rejected);
        return None;
    }
    report(m.len(), Some(inliers), PairStatus::Accepted);
    let (si, sj) = (scales[i], scales[j]);
    let pts = fit.inliers.iter().map(|&k| (Point::new(a[k].x / si, a[k].y / si), Point::new(b[k].x / sj, b[k].y / sj))).collect();
    let levels = fit.inliers.iter().map(|&k| feats[i].points[m[k].0].level.max(feats[j].points[m[k].1].level)).collect();
    // conjugate to full resolution: H_full = S_j⁻¹ · H · S_i
    let s_i = Homography([si, 0.0, 0.0, 0.0, si, 0.0, 0.0, 0.0, 1.0]);
    let s_j_inv = Homography([1.0 / sj, 0.0, 0.0, 0.0, 1.0 / sj, 0.0, 0.0, 0.0, 1.0]);
    Some(PairMatch { i, j, h: s_j_inv.mul(&fit.h).mul(&s_i), pts, levels })
}

/// Axis-aligned bounding box of a set of matched inlier points in work coordinates.
fn point_bounds(pts: impl IntoIterator<Item = Point>) -> Option<(f64, f64, f64, f64)> {
    let (mut x0, mut y0, mut x1, mut y1) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for p in pts {
        if p.x.is_finite() && p.y.is_finite() {
            x0 = x0.min(p.x);
            y0 = y0.min(p.y);
            x1 = x1.max(p.x);
            y1 = y1.max(p.y);
        }
    }
    (x1 > x0 + 1e-3 && y1 > y0 + 1e-3).then_some((x0, y0, x1, y1))
}

/// Whether `h` maps the rectangle `(x0, y0)..(x1, y1)` without crossing the line at infinity,
/// reflecting or folding it into a bowtie, or collapsing / exploding its area.
pub(crate) fn homography_plausible(h: &Homography, (x0, y0, x1, y1): (f64, f64, f64, f64)) -> bool {
    if !h.0.iter().all(|v| v.is_finite()) || !(x1 > x0 + 1e-3 && y1 > y0 + 1e-3) {
        return false;
    }
    let corners = [Point::new(x0, y0), Point::new(x1, y0), Point::new(x1, y1), Point::new(x0, y1)];
    let w_at = |p: Point| h.0[6] * p.x + h.0[7] * p.y + h.0[8];
    // Homographies are defined up to nonzero scale; normalise to the quad centre so `w / wc` is
    // invariant under overall sign and positive whenever every corner stays on the same side of
    // the destination camera's principal plane.
    let wc = w_at(Point::new(0.5 * (x0 + x1), 0.5 * (y0 + y1)));
    if !wc.is_finite() || wc.abs() <= 1e-12 {
        return false;
    }
    let mut mapped = [Point::ZERO; 4];
    for (k, &c) in corners.iter().enumerate() {
        let w = w_at(c);
        if !w.is_finite() || w / wc <= 1e-6 {
            return false;
        }
        let x = (h.0[0] * c.x + h.0[1] * c.y + h.0[2]) / w;
        let y = (h.0[3] * c.x + h.0[4] * c.y + h.0[5]) / w;
        if !x.is_finite() || !y.is_finite() {
            return false;
        }
        mapped[k] = Point::new(x, y);
    }
    // Strict convexity with positive orientation in y-down image coordinates rejects reflections
    // and self-intersecting quads.
    for k in 0..4 {
        let (a, b, c) = (mapped[k], mapped[(k + 1) % 4], mapped[(k + 2) % 4]);
        let cross = (b.x - a.x) * (c.y - b.y) - (b.y - a.y) * (c.x - b.x);
        if !cross.is_finite() || cross <= 0.0 {
            return false;
        }
    }
    let mut signed_area = 0.0;
    for k in 0..4 {
        let (a, b) = (mapped[k], mapped[(k + 1) % 4]);
        signed_area += a.x * b.y - b.x * a.y;
    }
    let ratio = (0.5 * signed_area) / ((x1 - x0) * (y1 - y0));
    ratio.is_finite() && (0.05..=20.0).contains(&ratio)
}

/// The largest connected component of the match graph (sorted image indices).
pub fn largest_component(n: usize, pairs: &[PairMatch]) -> Vec<usize> {
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(p: &mut [usize], x: usize) -> usize {
        let mut r = x;
        while p[r] != r {
            r = p[r];
        }
        let mut c = x;
        while p[c] != r {
            let nx = p[c];
            p[c] = r;
            c = nx;
        }
        r
    }
    for m in pairs {
        let (a, b) = (find(&mut parent, m.i), find(&mut parent, m.j));
        if a != b {
            parent[a] = b;
        }
    }
    let mut groups: std::collections::BTreeMap<usize, Vec<usize>> = Default::default();
    for i in 0..n {
        let r = find(&mut parent, i);
        groups.entry(r).or_default().push(i);
    }
    groups.into_values().max_by_key(|g| g.len()).unwrap_or_default()
}

/// Focal length candidates (f₀, f₁) from a homography between centred image coordinates.
pub fn focals_from_homography(h: &Homography) -> (Option<f64>, Option<f64>) {
    let m = h.0;
    let (h00, h01, h02, h10, h11, h12, h20, h21) = (m[0], m[1], m[2], m[3], m[4], m[5], m[6], m[7]);
    let pick = |n1: f64, d1: f64, n2: f64, d2: f64| -> Option<f64> {
        let a = (d1.abs() > 1e-12).then_some(n1 / d1).filter(|v| *v > 0.0);
        let b = (d2.abs() > 1e-12).then_some(n2 / d2).filter(|v| *v > 0.0);
        let v = match (a, b) {
            (Some(a), Some(b)) => {
                if d1.abs() > d2.abs() {
                    a
                } else {
                    b
                }
            }
            (Some(a), None) => a,
            (None, Some(b)) => b,
            _ => return None,
        };
        Some(v.sqrt())
    };
    // rows of K₁⁻¹HK₀ orthogonal / equal length → f₀; columns → f₁
    let f0 = pick(-h02 * h12, h00 * h10 + h01 * h11, h12 * h12 - h02 * h02, h00 * h00 + h01 * h01 - h10 * h10 - h11 * h11);
    let f1 = pick(-(h00 * h01 + h10 * h11), h20 * h21, h01 * h01 + h11 * h11 - h00 * h00 - h10 * h10, h20 * h20 - h21 * h21);
    (f0, f1)
}

fn centred(h: &Homography, ci: (f64, f64), cj: (f64, f64)) -> Homography {
    let ti = Homography([1.0, 0.0, ci.0, 0.0, 1.0, ci.1, 0.0, 0.0, 1.0]);
    let tj_inv = Homography([1.0, 0.0, -cj.0, 0.0, 1.0, -cj.1, 0.0, 0.0, 1.0]);
    tj_inv.mul(h).mul(&ti)
}

/// Initial cameras for `ids` (a connected set): shared focal `f0`, rotations chained along a
/// maximum spanning tree rooted at the best-connected image.
pub fn initial_cameras(ids: &[usize], sizes: &[(usize, usize)], pairs: &[PairMatch], f0: f64) -> Vec<Option<Camera>> {
    let n = sizes.len();
    let mut cams: Vec<Option<Camera>> = vec![None; n];
    let deg = |k: usize| pairs.iter().filter(|p| p.i == k || p.j == k).map(|p| p.pts.len()).sum::<usize>();
    let Some(&root) = ids.iter().max_by_key(|&&k| (deg(k), usize::MAX - k)) else { return cams };
    let c = |k: usize| (sizes[k].0 as f64 / 2.0, sizes[k].1 as f64 / 2.0);
    cams[root] = Some(Camera { f: f0, r: linalg::I3, cx: c(root).0, cy: c(root).1 });
    let mut edges: Vec<&PairMatch> = pairs.iter().filter(|p| ids.contains(&p.i) && ids.contains(&p.j)).collect();
    edges.sort_by_key(|p| std::cmp::Reverse(p.pts.len()));
    loop {
        let mut grew = false;
        for e in &edges {
            let (known, new, h) = match (cams[e.i].is_some(), cams[e.j].is_some()) {
                (true, false) => (e.i, e.j, e.h),
                (false, true) => (
                    e.j,
                    e.i,
                    match e.h.inverse() {
                        Some(h) => h,
                        None => continue,
                    },
                ),
                _ => continue,
            };
            // h maps `known` → `new`; R_new R_knownᵀ ≈ K_new⁻¹ H K_known
            let hc = centred(&h, c(known), c(new));
            let k = [[f0, 0.0, 0.0], [0.0, f0, 0.0], [0.0, 0.0, 1.0]];
            let kinv = [[1.0 / f0, 0.0, 0.0], [0.0, 1.0 / f0, 0.0], [0.0, 0.0, 1.0]];
            let hm = [[hc.0[0], hc.0[1], hc.0[2]], [hc.0[3], hc.0[4], hc.0[5]], [hc.0[6], hc.0[7], hc.0[8]]];
            let rel = linalg::mul3(&linalg::mul3(&kinv, &hm), &k);
            let d = linalg::det3(&rel);
            if !d.is_finite() || d.abs() < 1e-12 {
                continue;
            }
            let s = d.signum() * d.abs().cbrt();
            let rel = rel.map(|r| r.map(|v| v / s));
            let rel = linalg::orthonormalize(&rel);
            let Some(rk) = cams[known].map(|c| c.r) else { continue };
            cams[new] = Some(Camera { f: f0, r: linalg::mul3(&rel, &rk), cx: c(new).0, cy: c(new).1 });
            grew = true;
        }
        if !grew {
            break;
        }
    }
    cams
}

/// Bundle adjustment result.
#[derive(Clone, Debug)]
pub struct Adjusted {
    pub cameras: Vec<Option<Camera>>,
    /// RMS reprojection error (pixels) before and after.
    pub rms_before: f64,
    pub rms: f64,
    pub iterations: usize,
}

struct Obs {
    i: usize,
    j: usize,
    a: Point,
    b: Point,
}

/// Residuals of one match: image-j point projected into i, and image-i point into j.
fn residual(ci: &Camera, cj: &Camera, a: Point, b: Point) -> [f64; 4] {
    let big = 1e3;
    let p = ci.project(cj.ray(b.x, b.y));
    let q = cj.project(ci.ray(a.x, a.y));
    let (r0, r1) = p.map_or((big, big), |(x, y)| (x - a.x, y - a.y));
    let (r2, r3) = q.map_or((big, big), |(x, y)| (x - b.x, y - b.y));
    [r0, r1, r2, r3]
}

fn perturb(c: &Camera, k: usize, eps: f64) -> Camera {
    let mut c = *c;
    if k < 3 {
        let mut w = [0.0; 3];
        w[k] = eps;
        c.r = linalg::mul3(&linalg::rodrigues(w), &c.r);
    } else {
        c.f += eps;
    }
    c
}

fn clamp_focal(c: &Camera, f_next: f64) -> f64 {
    let long = (2.0 * c.cx.abs()).max(2.0 * c.cy.abs());
    if long > 0.0 { f_next.clamp((0.1 * long).max(1.0), (20.0 * long).max(1.0)) } else { f_next.max(1.0) }
}

/// Levenberg–Marquardt over (rotation increment, focal) of every camera except the anchor's
/// rotation (gauge freedom). At most `max_per_pair` matches per pair are used.
pub fn bundle_adjust(cams: &[Option<Camera>], pairs: &[PairMatch], anchor: usize, max_per_pair: usize) -> Adjusted {
    let n = cams.len();
    let idx: Vec<Option<usize>> = {
        let mut k = 0;
        cams.iter()
            .map(|c| {
                c.map(|_| {
                    k += 1;
                    k - 1
                })
            })
            .collect()
    };
    let m = idx.iter().flatten().count();
    let np = 4 * m;
    let mut obs = Vec::new();
    for p in pairs {
        if cams[p.i].is_none() || cams[p.j].is_none() {
            continue;
        }
        // prefer the precisely located (fine-level) matches when there are enough of them
        let fine: Vec<usize> = (0..p.pts.len()).filter(|&k| p.levels.get(k).is_none_or(|l| *l <= 1)).collect();
        let use_idx: Vec<usize> = if fine.len() >= 16 { fine } else { (0..p.pts.len()).collect() };
        let step = (use_idx.len() / max_per_pair.max(1)).max(1);
        for &k in use_idx.iter().step_by(step) {
            let (a, b) = p.pts[k];
            obs.push(Obs { i: p.i, j: p.j, a, b });
        }
    }
    let mut cur: Vec<Option<Camera>> = cams.to_vec();
    let sigma = 2.0f64;
    let cost = |cs: &[Option<Camera>]| -> (f64, f64) {
        let (mut c, mut sq) = (0.0, 0.0);
        for o in &obs {
            // every observation joins two posed cameras (see `obs` above)
            let (Some(ci), Some(cj)) = (cs[o.i].as_ref(), cs[o.j].as_ref()) else { continue };
            let r = residual(ci, cj, o.a, o.b);
            for v in r {
                let a = v.abs();
                sq += v * v;
                c += if a <= sigma { 0.5 * v * v } else { sigma * (a - 0.5 * sigma) };
            }
        }
        (c, (sq / (obs.len().max(1) * 4) as f64).sqrt())
    };
    let (mut c0, rms_before) = cost(&cur);
    let mut lambda = 1e-3;
    let mut iterations = 0;
    let _ = n;
    for _ in 0..100 {
        iterations += 1;
        // normal equations (Huber IRLS weights)
        let (jtj, jtr) = obs
            .par_iter()
            .fold(
                || (vec![0.0f64; np * np], vec![0.0f64; np]),
                |(mut jtj, mut jtr), o| {
                    let (Some(ci), Some(cj)) = (cur[o.i].as_ref(), cur[o.j].as_ref()) else { return (jtj, jtr) };
                    let r = residual(ci, cj, o.a, o.b);
                    let mut cols: Vec<(usize, [f64; 4])> = Vec::with_capacity(8);
                    for (cam, which) in [(o.i, 0), (o.j, 1)] {
                        let Some(i) = idx[cam] else { continue };
                        let base = 4 * i;
                        for k in 0..4 {
                            if k < 3 && cam == anchor {
                                continue;
                            }
                            let c = if which == 0 { ci } else { cj };
                            let eps = if k < 3 { 1e-6 } else { 1e-4 * c.f };
                            let pc = perturb(c, k, eps);
                            let rr = if which == 0 { residual(&pc, cj, o.a, o.b) } else { residual(ci, &pc, o.a, o.b) };
                            let mut d = [0.0; 4];
                            for t in 0..4 {
                                d[t] = (rr[t] - r[t]) / eps;
                            }
                            cols.push((base + k, d));
                        }
                    }
                    for t in 0..4 {
                        let a = r[t].abs();
                        let w = if a <= sigma { 1.0 } else { sigma / a };
                        for &(p, dp) in &cols {
                            jtr[p] += w * dp[t] * r[t];
                            for &(q, dq) in &cols {
                                jtj[p * np + q] += w * dp[t] * dq[t];
                            }
                        }
                    }
                    (jtj, jtr)
                },
            )
            .reduce(
                || (vec![0.0f64; np * np], vec![0.0f64; np]),
                |(mut a, mut b), (c, d)| {
                    for (x, y) in a.iter_mut().zip(&c) {
                        *x += y;
                    }
                    for (x, y) in b.iter_mut().zip(&d) {
                        *x += y;
                    }
                    (a, b)
                },
            );
        let mut improved = false;
        for _ in 0..10 {
            let mut a = jtj.clone();
            for p in 0..np {
                let d = a[p * np + p];
                a[p * np + p] = d + lambda * d.max(1e-9) + 1e-12;
            }
            let Some(delta) = linalg::solve(a, jtr.iter().map(|v| -v).collect(), np) else {
                lambda *= 10.0;
                continue;
            };
            let mut trial = cur.clone();
            for (cam, c) in trial.iter_mut().enumerate() {
                let (Some(c), Some(b)) = (c.as_mut(), idx[cam]) else { continue };
                let b = 4 * b;
                if cam != anchor {
                    c.r = linalg::orthonormalize(&linalg::mul3(&linalg::rodrigues([delta[b], delta[b + 1], delta[b + 2]]), &c.r));
                }
                c.f = clamp_focal(c, c.f + delta[b + 3]);
            }
            let (c1, _) = cost(&trial);
            if c1 < c0 {
                let rel = (c0 - c1) / c0.max(1e-300);
                cur = trial;
                c0 = c1;
                lambda = (lambda * 0.3).max(1e-9);
                improved = rel > 1e-9;
                break;
            }
            lambda *= 10.0;
        }
        if !improved {
            break;
        }
    }
    let (_, rms) = cost(&cur);
    Adjusted { cameras: cur, rms_before, rms, iterations }
}

/// Rotate the world so that it is level: "down" (+y) is the direction most perpendicular to every
/// camera's x axis, and "forward" (+z) the mean viewing direction.
pub fn straighten(cams: &mut [Option<Camera>]) {
    let rs: Vec<M3> = cams.iter().flatten().map(|c| c.r).collect();
    if rs.is_empty() {
        return;
    }
    let mut cov = [0.0f64; 9];
    let (mut ysum, mut zsum, mut xsum) = ([0.0; 3], [0.0; 3], [0.0; 3]);
    for r in &rs {
        let (x, y, z) = (r[0], r[1], r[2]);
        for a in 0..3 {
            for b in 0..3 {
                cov[a * 3 + b] += x[a] * x[b];
            }
            ysum[a] += y[a];
            zsum[a] += z[a];
            xsum[a] += x[a];
        }
    }
    let (vals, vecs) = linalg::sym_eigen(&cov, 3);
    let total = vals.iter().sum::<f64>().max(1e-12);
    let mut down = [vecs[0][0], vecs[0][1], vecs[0][2]];
    if vals[1] < 1e-3 * total {
        // all x axes (nearly) parallel (a vertical sweep): use the mean camera "down" made
        // perpendicular to the common x axis
        let xa = linalg::normalize(xsum);
        let y = linalg::normalize(ysum);
        let k = linalg::dot(y, xa);
        down = linalg::normalize([y[0] - k * xa[0], y[1] - k * xa[1], y[2] - k * xa[2]]);
    }
    if linalg::dot(down, ysum) < 0.0 {
        down = down.map(|v| -v);
    }
    let z = linalg::normalize(zsum);
    let k = linalg::dot(z, down);
    let fwd = linalg::normalize([z[0] - k * down[0], z[1] - k * down[1], z[2] - k * down[2]]);
    let right = linalg::cross(down, fwd);
    let w = [right, down, fwd];
    let wt = linalg::transpose3(&w);
    for c in cams.iter_mut().flatten() {
        c.r = linalg::mul3(&c.r, &wt);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focal_from_a_rotation_homography() {
        let f = 900.0;
        let r = linalg::rodrigues([0.05, 0.3, 0.02]);
        let k = [[f, 0.0, 0.0], [0.0, f, 0.0], [0.0, 0.0, 1.0]];
        let kinv = [[1.0 / f, 0.0, 0.0], [0.0, 1.0 / f, 0.0], [0.0, 0.0, 1.0]];
        let h = linalg::mul3(&linalg::mul3(&k, &r), &kinv);
        let hh = Homography([h[0][0], h[0][1], h[0][2], h[1][0], h[1][1], h[1][2], h[2][0], h[2][1], h[2][2]]);
        let (a, b) = focals_from_homography(&hh);
        assert!((a.unwrap() - f).abs() < 1.0, "{a:?}");
        assert!((b.unwrap() - f).abs() < 1.0, "{b:?}");
    }

    fn synthetic_pair(h: Homography, skip_band: Option<(f64, f64)>) -> [Features; 2] {
        let mut rng = ransac::Rng::new(4477);
        let mut a = Features::default();
        let mut b = Features::default();
        while a.len() < 80 {
            let x = 40.0 + rng.unit() * 720.0;
            if skip_band.is_some_and(|(lo, hi)| (lo..hi).contains(&x)) {
                continue;
            }
            let p = Point::new(x, 30.0 + rng.unit() * 540.0);
            let q = h.apply(p);
            let desc = std::array::from_fn(|_| rng.unit() as f32);
            for (f, pt) in [(&mut a, p), (&mut b, q)] {
                f.points.push(features::Keypoint { x: pt.x as f32, y: pt.y as f32, level: 0, angle: 0.0, strength: 1.0 });
                f.desc.push(desc);
            }
        }
        [a, b]
    }

    #[test]
    fn match_pair_rejects_degenerate_homographies() {
        let run = |h: Homography, skip_band: Option<(f64, f64)>| {
            let feats = synthetic_pair(h, skip_band);
            let mut status = None;
            let matched = match_pair(&feats, &[1.0, 1.0], 0, 1, |_, _, s| status = Some(s));
            (matched, status)
        };
        // Reflection across x: orientation reverses (negative signed area).
        let reflection = Homography([-1.0, 0.0, 800.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
        let (matched, status) = run(reflection, None);
        assert!(matched.is_none(), "reflection homography must be rejected");
        assert_eq!(status, Some(PairStatus::Rejected));

        // Non-singular homography whose line at infinity (0.004·x - 1 = 0, x = 250) crosses the frame.
        let line_at_infinity = Homography([1.0, 0.0, 100.0, 0.0, 1.0, 0.0, 0.004, 0.0, -1.0]);
        let (matched, status) = run(line_at_infinity, Some((180.0, 320.0)));
        assert!(matched.is_none(), "line-at-infinity homography must be rejected");
        assert_eq!(status, Some(PairStatus::Rejected));

        // Extreme area collapse (0.1× scale → 0.01 area ratio).
        let collapsed = Homography([0.1, 0.0, 100.0, 0.0, 0.1, 100.0, 0.0, 0.0, 1.0]);
        let (matched, status) = run(collapsed, None);
        assert!(matched.is_none(), "collapsed homography must be rejected");
        assert_eq!(status, Some(PairStatus::Rejected));

        // Legitimate wide-angle tilted camera rotation (f = 600 on 800×600, yaw 32°, pitch 8°, roll 6°).
        let f = 600.0;
        let r = linalg::rodrigues([8.0f64.to_radians(), 32.0f64.to_radians(), 6.0f64.to_radians()]);
        let k = [[f, 0.0, 400.0], [0.0, f, 300.0], [0.0, 0.0, 1.0]];
        let kinv = [[1.0 / f, 0.0, -400.0 / f], [0.0, 1.0 / f, -300.0 / f], [0.0, 0.0, 1.0]];
        let hm = linalg::mul3(&linalg::mul3(&k, &r), &kinv);
        let valid = Homography([hm[0][0], hm[0][1], hm[0][2], hm[1][0], hm[1][1], hm[1][2], hm[2][0], hm[2][1], hm[2][2]]);
        let (matched, status) = run(valid, None);
        assert!(matched.is_some(), "legitimate wide-angle tilted panorama pair must be accepted");
        assert_eq!(status, Some(PairStatus::Accepted));

        // 16 mm ultrawide pair (f = 444 on 1000×667, yaw -45°): non-overlapping far-left features lie behind camera 1's
        // principal plane, while matched inliers in the overlap region stay valid and must be accepted.
        let fu = 444.0;
        let ru = linalg::rodrigues([0.0, -45.0f64.to_radians(), 0.0]);
        let ku = [[fu, 0.0, 500.0], [0.0, fu, 333.5], [0.0, 0.0, 1.0]];
        let ku_inv = [[1.0 / fu, 0.0, -500.0 / fu], [0.0, 1.0 / fu, -333.5 / fu], [0.0, 0.0, 1.0]];
        let hmu = linalg::mul3(&linalg::mul3(&ku, &ru), &ku_inv);
        let ultra = Homography([hmu[0][0], hmu[0][1], hmu[0][2], hmu[1][0], hmu[1][1], hmu[1][2], hmu[2][0], hmu[2][1], hmu[2][2]]);
        let mut rng = ransac::Rng::new(1645);
        let (mut ua, mut ub) = (Features::default(), Features::default());
        for _ in 0..80 {
            let p = Point::new(500.0 + rng.unit() * 480.0, 40.0 + rng.unit() * 580.0);
            let q = ultra.apply(p);
            let desc = std::array::from_fn(|_| rng.unit() as f32);
            for (fset, pt) in [(&mut ua, p), (&mut ub, q)] {
                fset.points.push(features::Keypoint { x: pt.x as f32, y: pt.y as f32, level: 0, angle: 0.0, strength: 1.0 });
                fset.desc.push(desc);
            }
        }
        // Unmatched feature at the far-left edge of frame 0 (behind camera 1's principal plane).
        ua.points.push(features::Keypoint { x: 2.0, y: 333.0, level: 0, angle: 0.0, strength: 1.0 });
        ua.desc.push([0.0; 64]);
        let mut status = None;
        let matched = match_pair(&[ua, ub], &[1.0, 1.0], 0, 1, |_, _, s| status = Some(s));
        assert!(matched.is_some(), "16 mm ultrawide panorama pair with non-overlapping edge behind camera must be accepted");
        assert_eq!(status, Some(PairStatus::Accepted));
    }

    #[test]
    fn bundle_adjust_focal_clamp_stays_in_physical_range() {
        let cam = Camera { f: 800.0, r: linalg::I3, cx: 400.0, cy: 300.0 };
        assert_eq!(clamp_focal(&cam, 1.0), 80.0);
        assert_eq!(clamp_focal(&cam, 100_000.0), 16_000.0);
        assert_eq!(clamp_focal(&cam, 950.0), 950.0);
    }
}
