//! The brush stroke being painted, drawn on the photo while the button is held (issue #517).
//!
//! The committed stroke is rasterized by the pipeline ([`lightcraft_pipeline::masks::brush_dabs`]
//! and friends): dabs a quarter radius apart along the path, each with a hard core and a smooth
//! feather, flow accumulating up to density. The live stroke places and paints its dabs with the
//! same functions, at screen resolution, so letting go of the button doesn't change what's
//! covered. It's incremental: each frame stamps only the dabs of the samples added since the last
//! one and uploads only the rectangle they touched.

use egui::{Color32, ColorImage, Pos2, Rect, TextureHandle, TextureOptions, pos2};
use lightcraft_geom::Point;
use lightcraft_pipeline::masks::{
    accumulate, dab_alpha, feather_dab, feather_dab_reaching, pressure_flow, pressure_radius, push_dabs_counted, push_pressures, rim_reach,
    rim_reach_radius, stroke_coverage, travel_flow,
};

/// The largest live-stroke buffer edge (pixels); a bigger canvas is painted at a lower resolution.
const MAX_SIDE: usize = 4096;

/// What a stroke is painted with; a change (a new canvas size, zoom, brush) repaints it from its
/// first sample.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiveParams {
    /// The area the stroke may cover (screen points): the canvas.
    pub clip: Rect,
    /// Buffer pixels per screen point.
    pub scale: f32,
    /// Brush radius (screen points) and its hard core (no feather), as the pipeline computes them.
    pub r: f32,
    pub hard: f32,
    /// Flow and density, 0..1.
    pub flow: f32,
    pub density: f32,
    /// Flow is coverage per brush radius travelled (process V15, `masks::flow_per_radius`), as the
    /// committed stroke paints it.
    pub per_radius: bool,
    /// The stroke's edge is feathered as one dab's is (process V16, `masks::stroke_feather`), as
    /// the committed stroke paints it.
    pub by_stroke: bool,
    /// Under `by_stroke`, each dab's Flow fades in across its rim (process V39, `masks::soft_dab_rim`), as the committed
    /// stroke paints it.
    pub soft_rim: bool,
    /// Overlay colour and its opacity (0..1) at full coverage.
    pub color: [u8; 3],
    pub opacity: f32,
}

/// An in-progress stroke's coverage at screen resolution and the texture showing it.
pub struct LiveStroke {
    params: LiveParams,
    w: usize,
    h: usize,
    alpha: Vec<f32>,
    /// Under `by_stroke`, the Flow build-up and the edge `alpha` is made of (`masks::feather_dab`).
    build: Vec<f32>,
    edge: Vec<f32>,
    /// Samples stamped so far, and the last one (buffer pixels).
    placed: usize,
    /// Total dabs emitted across every stamp, including the first sample.
    emitted: usize,
    last: Option<Point>,
    /// The pen pressure of the last stamped sample.
    last_pressure: f32,
    /// The last dab painted (buffer pixels): how far the next one travelled.
    last_dab: Option<Point>,
    /// Buffer pixels painted since the last upload: (x0, y0, x1, y1), exclusive ends.
    dirty: Option<(usize, usize, usize, usize)>,
    texture: Option<TextureHandle>,
}

impl LiveStroke {
    fn new(params: LiveParams) -> LiveStroke {
        let scale = buffer_scale(params.clip, params.scale);
        let params = LiveParams { scale, ..params };
        let (w, h) = buffer_size(params.clip, scale);
        LiveStroke {
            params,
            w,
            h,
            alpha: vec![0.0; w * h],
            build: if params.by_stroke { vec![0.0; w * h] } else { Vec::new() },
            edge: if params.by_stroke { vec![0.0; w * h] } else { Vec::new() },
            placed: 0,
            emitted: 0,
            last: None,
            last_pressure: 1.0,
            last_dab: None,
            dirty: None,
            texture: None,
        }
    }

    /// Stroke coverage (0..1) at buffer pixel `(x, y)`; 0 outside.
    pub fn coverage(&self, x: usize, y: usize) -> f32 {
        if x >= self.w {
            return 0.0;
        }
        y.checked_mul(self.w).and_then(|i| i.checked_add(x)).and_then(|i| self.alpha.get(i)).copied().unwrap_or(0.0)
    }

    /// Buffer size (pixels) and pixels per screen point.
    pub fn size(&self) -> ([usize; 2], f32) {
        ([self.w, self.h], self.params.scale)
    }

    /// Stamp the dabs of `points` (screen positions of the stroke's samples so far) not yet
    /// painted, at the pen pressures `pressure` (one per point; empty: full pressure), as the
    /// pipeline scales them. Returns `true` when anything new was painted.
    pub fn stamp(&mut self, points: &[Pos2], pressure: &[f32]) -> bool {
        let Some(new) = points.get(self.placed..) else { return false };
        if new.is_empty() {
            return false;
        }
        let LiveParams { clip, scale, r, hard, flow, density, per_radius, by_stroke, soft_rim, .. } = self.params;
        let soft_rim = by_stroke && soft_rim;
        let (r, hard) = ((r * scale) as f64, (hard * scale) as f64);
        let mut dabs = Vec::new();
        let mut pressures = Vec::new();
        let first = self.placed;
        for (k, q) in new.iter().enumerate() {
            let q = Point::new(((q.x - clip.left()) * scale) as f64, ((q.y - clip.top()) * scale) as f64);
            let before = dabs.len();
            if push_dabs_counted(&mut dabs, &mut self.emitted, self.last, q, r) {
                let pq = pressure.get(first + k).or(pressure.last()).copied().unwrap_or(1.0);
                let from = if self.last.is_some() { self.last_pressure } else { pq };
                push_pressures(&mut pressures, dabs.len() - before, from, pq);
                self.last = Some(q);
                self.last_pressure = pq;
            }
        }
        self.placed = points.len();
        let base = (r, hard);
        for (d, p) in dabs.into_iter().zip(pressures) {
            if !(d.x.is_finite() && d.y.is_finite()) {
                continue;
            }
            let r = pressure_radius(base.0, p);
            let hard = if base.0 > 0.0 { base.1 * r / base.0 } else { base.1 };
            let flow = pressure_flow(flow, p);
            // the first dab counts one radius, as the committed stroke's does
            let travelled = self.last_dab.map_or(r, |a| a.dist(d));
            self.last_dab = Some(d);
            let flow = if per_radius { travel_flow(flow, travelled, r) } else { flow };
            // (under V39 the build-up reaches past the rim by half the feather, `masks::rim_reach_radius`)
            let reach = if soft_rim { rim_reach_radius(r, hard) } else { r };
            let x0 = (d.x - reach).floor().clamp(0.0, self.w as f64) as usize;
            let x1 = (d.x + reach).ceil().clamp(0.0, self.w as f64) as usize;
            let y0 = (d.y - reach).floor().clamp(0.0, self.h as f64) as usize;
            let y1 = (d.y + reach).ceil().clamp(0.0, self.h as f64) as usize;
            if x0 >= x1 || y0 >= y1 {
                continue;
            }
            for y in y0..y1 {
                let span = y * self.w + x0..y * self.w + x1;
                let Some(row) = self.alpha.get_mut(span.clone()) else { continue };
                let (build, edge) = (self.build.get_mut(span.clone()), self.edge.get_mut(span));
                match (build, edge) {
                    (Some(build), Some(edge)) if by_stroke => {
                        for (x, ((v, b), e)) in (x0..x1).zip(row.iter_mut().zip(build.iter_mut()).zip(edge.iter_mut())) {
                            let dd = Point::new(x as f64 + 0.5, y as f64 + 0.5).dist(d);
                            if dd > reach {
                                continue;
                            }
                            if soft_rim {
                                feather_dab_reaching(b, e, dab_alpha(dd, r, hard), flow, rim_reach(dd, r, hard));
                            } else {
                                feather_dab(b, e, dab_alpha(dd, r, hard), flow);
                            }
                            *v = stroke_coverage(*b, *e, density);
                        }
                    }
                    _ => {
                        for (x, v) in (x0..x1).zip(row.iter_mut()) {
                            let dd = Point::new(x as f64 + 0.5, y as f64 + 0.5).dist(d);
                            if dd > r {
                                continue;
                            }
                            *v = accumulate(*v, dab_alpha(dd, r, hard), flow, density);
                        }
                    }
                }
            }
            self.dirty = Some(match self.dirty {
                Some((a, b, c, e)) => (a.min(x0), b.min(y0), c.max(x1), e.max(y1)),
                None => (x0, y0, x1, y1),
            });
        }
        true
    }

    /// The overlay colour of coverage `a`.
    fn pixel(&self, a: f32) -> Color32 {
        let [r, g, b] = self.params.color;
        let alpha = (a * self.params.opacity * 255.0).round().clamp(0.0, 255.0) as u8;
        Color32::from_rgba_unmultiplied(r, g, b, alpha)
    }

    fn region(&self, (x0, y0, x1, y1): (usize, usize, usize, usize)) -> ColorImage {
        let mut px = Vec::with_capacity((x1 - x0) * (y1 - y0));
        for y in y0..y1 {
            for x in x0..x1 {
                px.push(self.pixel(self.coverage(x, y)));
            }
        }
        ColorImage::new([x1 - x0, y1 - y0], px)
    }

    /// Bring the texture up to date (the whole buffer the first time, then only what changed).
    fn upload(&mut self, ctx: &egui::Context) -> Option<&TextureHandle> {
        match (&mut self.texture, self.dirty.take()) {
            (None, _) => {
                let image = self.region((0, 0, self.w, self.h));
                self.texture = Some(ctx.load_texture("brush-live-stroke", image, TextureOptions::LINEAR));
            }
            (Some(_), Some(rect)) => {
                let image = self.region(rect);
                if let Some(t) = &mut self.texture {
                    t.set_partial([rect.0, rect.1], image, TextureOptions::LINEAR);
                }
            }
            (Some(_), None) => {}
        }
        self.texture.as_ref()
    }
}

/// Pixels per screen point of a buffer covering `clip`: `want`, lowered so no edge exceeds
/// [`MAX_SIDE`].
fn buffer_scale(clip: Rect, want: f32) -> f32 {
    let want = if want.is_finite() && want > 0.0 { want } else { 1.0 };
    let long = clip.width().max(clip.height());
    if long.is_finite() && long * want > MAX_SIDE as f32 { MAX_SIDE as f32 / long } else { want }
}

fn buffer_size(clip: Rect, scale: f32) -> (usize, usize) {
    let side = |v: f32| {
        let v = (v * scale).ceil();
        if v.is_finite() { (v.max(1.0) as usize).min(MAX_SIDE) } else { 1 }
    };
    (side(clip.width()), side(clip.height()))
}

/// Paint the live stroke whose samples so far are `points` (screen positions) into `painter`,
/// keeping its buffer in `slot` (a new stroke, or new parameters, start it afresh).
pub fn paint(slot: &mut Option<LiveStroke>, ctx: &egui::Context, painter: &egui::Painter, params: LiveParams, points: &[Pos2], pressure: &[f32]) {
    let fresh = match slot {
        Some(s) => {
            // the same stroke when painted with the same parameters (at the scale it settled on)
            let same = s.params == LiveParams { scale: buffer_scale(params.clip, params.scale), ..params };
            !same || points.len() < s.placed
        }
        None => true,
    };
    if fresh {
        *slot = Some(LiveStroke::new(params));
    }
    let Some(s) = slot else { return };
    s.stamp(points, pressure);
    let clip = s.params.clip;
    // the buffer's pixels may overhang the canvas by a fraction of a pixel: map them exactly
    let (w, h, scale) = (s.w as f32, s.h as f32, s.params.scale);
    let rect = Rect::from_min_size(clip.min, egui::vec2(w / scale, h / scale));
    if let Some(t) = s.upload(ctx) {
        painter.image(t.id(), rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::vec2;

    fn params() -> LiveParams {
        LiveParams {
            clip: Rect::from_min_size(Pos2::ZERO, vec2(400.0, 200.0)),
            scale: 1.0,
            r: 10.0,
            hard: 5.0,
            flow: 1.0,
            density: 1.0,
            per_radius: true,
            by_stroke: false,
            soft_rim: false,
            color: [230, 30, 40],
            opacity: 0.5,
        }
    }

    /// Issue #517: two samples far apart (a fast stroke) paint a continuous band between them,
    /// Process V15: the live stroke adds Flow per brush radius travelled, as the committed one does,
    /// so a slow drag (a sample every point) and a fast one cover a point the same; a stroke's centre
    /// at Flow 25 is covered by 1 − 0.75² (Feather 0 here). Before V15 the slow drag built up more.
    #[test]
    fn flow_per_radius_does_not_depend_on_the_drag_speed() {
        let p = LiveParams { flow: 0.25, hard: 10.0, ..params() };
        let paint = |per_radius: bool, step: usize| {
            let mut s = LiveStroke::new(LiveParams { per_radius, ..p });
            let pts: Vec<Pos2> = (20..=380).step_by(step).map(|x| pos2(x as f32, 100.0)).collect();
            for n in 1..=pts.len() {
                s.stamp(&pts[..n], &[]);
            }
            s.coverage(200, 100)
        };
        let (fast, slow) = (paint(true, 360), paint(true, 1));
        assert!((fast - 0.4375).abs() < 0.03, "{fast}");
        assert!((fast - slow).abs() < 0.02, "fast {fast} vs slow {slow}");
        assert!(paint(false, 1) > paint(false, 360), "before V15 a slow drag builds up more");
    }

    /// not two separate dabs.
    #[test]
    fn a_fast_segment_is_painted_continuously() {
        let mut s = LiveStroke::new(params());
        s.stamp(&[pos2(20.0, 100.0)], &[]);
        s.stamp(&[pos2(20.0, 100.0), pos2(380.0, 100.0)], &[]);
        for x in 20..380 {
            assert!(s.coverage(x, 100) > 0.99, "a gap at x = {x}: {}", s.coverage(x, 100));
        }
        // the feather: full inside the core, fading to nothing at the radius
        assert!(s.coverage(200, 104) > 0.99);
        assert!((0.01..0.99).contains(&s.coverage(200, 108)), "{}", s.coverage(200, 108));
        assert_eq!(s.coverage(200, 111), 0.0);
    }

    /// Process V16 (`by_stroke`): the live stroke's edge falls off over the feather as one dab's
    /// does, as the committed stroke's does (`masks::stroke_coverage`), where accumulating every
    /// dab piles the soft edges up; stamped a frame at a time it is the same.
    #[test]
    fn by_stroke_the_live_edge_is_feathered_as_one_dab() {
        let soft = LiveParams { hard: 0.0, by_stroke: true, ..params() };
        let mut s = LiveStroke::new(soft);
        s.stamp(&[pos2(20.0, 100.0), pos2(380.0, 100.0)], &[]);
        for dy in 0..10 {
            let want = dab_alpha(dy as f64 + 0.5, 10.0, 0.0);
            let got = s.coverage(200, 100 + dy);
            assert!((got - want).abs() < 0.02, "{dy} px off the line: {got}, one dab paints {want}");
        }
        let mut old = LiveStroke::new(LiveParams { by_stroke: false, ..soft });
        old.stamp(&[pos2(20.0, 100.0), pos2(380.0, 100.0)], &[]);
        assert!(old.coverage(200, 105) > s.coverage(200, 105) + 0.2, "{} vs {}", old.coverage(200, 105), s.coverage(200, 105));
        let pts = [pos2(30.0, 40.0), pos2(200.0, 150.0), pos2(390.0, 20.0)];
        let (mut once, mut steps) = (LiveStroke::new(LiveParams { flow: 0.4, ..soft }), LiveStroke::new(LiveParams { flow: 0.4, ..soft }));
        once.stamp(&pts, &[]);
        for n in 1..=pts.len() {
            steps.stamp(&pts[..n], &[]);
        }
        assert_eq!(once.alpha, steps.alpha);
    }

    /// Process V39 (`soft_rim`, issue #6719): below Flow 100 the live stroke has no step at a dab's rim inside it, as the
    /// committed stroke has none; under V16 to V37 the first dab's rim, one radius into the stroke, is a step. Stamped a
    /// frame at a time it is the same.
    #[test]
    fn with_a_soft_rim_the_live_stroke_has_no_step_inside_it() {
        let soft = LiveParams { r: 40.0, hard: 20.0, flow: 0.6, by_stroke: true, soft_rim: true, ..params() };
        let pts: Vec<Pos2> = (0..=60).map(|i| pos2(60.0 + 3.0 * i as f32, 100.0)).collect();
        let step = |p: LiveParams| {
            let mut s = LiveStroke::new(p);
            s.stamp(&pts, &[]);
            (60..240).map(|x| (s.coverage(x + 1, 100) - s.coverage(x, 100)).abs()).fold(0.0, f32::max)
        };
        let (new, old) = (step(soft), step(LiveParams { soft_rim: false, ..soft }));
        assert!(new < 0.25 * old, "a step of {new}, where V37's is {old}");
        let (mut once, mut steps) = (LiveStroke::new(soft), LiveStroke::new(soft));
        once.stamp(&pts, &[]);
        for n in 1..=pts.len() {
            steps.stamp(&pts[..n], &[]);
        }
        assert_eq!(once.alpha, steps.alpha);
    }

    /// Painting the samples one frame at a time gives the same coverage as all at once (what the
    /// committed stroke does).
    #[test]
    fn incremental_stamping_matches_painting_the_whole_path() {
        let pts = [pos2(30.0, 40.0), pos2(200.0, 150.0), pos2(210.0, 152.0), pos2(390.0, 20.0)];
        let mut once = LiveStroke::new(LiveParams { flow: 0.4, ..params() });
        once.stamp(&pts, &[]);
        let mut steps = LiveStroke::new(LiveParams { flow: 0.4, ..params() });
        for n in 1..=pts.len() {
            steps.stamp(&pts[..n], &[]);
        }
        assert_eq!(once.alpha, steps.alpha);
    }

    /// Crossing the budget in separate frames must match one stamp, including pressure state.
    #[test]
    fn incremental_stamping_respects_the_whole_stroke_budget() {
        use lightcraft_pipeline::masks::MAX_STROKE_DABS;

        let pts = [pos2(20.0, 20.0), pos2(80.0, 20.0), pos2(200.0, 80.0), pos2(21.0, 20.0)];
        let pressure = [0.2, 0.4, 1.0, 0.9];
        let mut once = LiveStroke::new(LiveParams { flow: 0.4, ..params() });
        once.emitted = MAX_STROKE_DABS - 3;
        once.stamp(&pts, &pressure);
        let mut steps = LiveStroke::new(once.params);
        steps.emitted = MAX_STROKE_DABS - 3;
        for n in 1..=pts.len() {
            steps.stamp(&pts[..n], &pressure[..n]);
        }
        assert_eq!(once.alpha, steps.alpha);
        assert_eq!(once.emitted, MAX_STROKE_DABS);
        assert_eq!(steps.emitted, once.emitted);
        assert_eq!(once.last, Some(Point::new(80.0, 20.0)));
        assert_eq!(steps.last, once.last);
        assert_eq!(once.last_pressure, pressure[1]);
        assert_eq!(steps.last_pressure, once.last_pressure);
        assert!(once.coverage(80, 20) > 0.0);
        assert_eq!(once.coverage(200, 80), 0.0);
        let alpha = steps.alpha.clone();
        let more = [pts[0], pts[1], pts[2], pts[3], pos2(300.0, 100.0)];
        steps.stamp(&more, &[1.0; 5]);
        assert_eq!(steps.alpha, alpha, "later frames cannot paint or reconnect discarded samples");
        assert_eq!(steps.last, once.last);
        assert_eq!(steps.last_pressure, once.last_pressure);
        assert_eq!(steps.emitted, MAX_STROKE_DABS);
    }

    #[test]
    fn hostile_input_paints_nothing_and_does_not_panic() {
        let mut s = LiveStroke::new(params());
        s.stamp(&[pos2(f32::NAN, 3.0), pos2(f32::INFINITY, -1e30), pos2(-5000.0, 9000.0)], &[]);
        assert!(s.alpha.iter().all(|a| *a == 0.0));
        // an enormous canvas is painted at a capped resolution
        let big = LiveStroke::new(LiveParams { clip: Rect::from_min_size(Pos2::ZERO, vec2(1e6, 10.0)), scale: 2.0, ..params() });
        assert!(big.w <= MAX_SIDE && big.h >= 1);
    }

    /// The live stroke scales its dabs by pen pressure as the committed one does: a light touch paints a thinner,
    /// fainter line, and a pressure list shorter than the points (or hostile values) is handled.
    #[test]
    fn pen_pressure_thins_and_fades_the_live_stroke() {
        let pts = [pos2(20.0, 100.0), pos2(380.0, 100.0)];
        let mut full = LiveStroke::new(params());
        full.stamp(&pts, &[]);
        let mut light = LiveStroke::new(params());
        light.stamp(&pts, &[0.2, 0.2]);
        let rows = |s: &LiveStroke| (0..s.h).filter(|y| s.coverage(200, *y) > 0.01).count();
        assert!(rows(&light) < rows(&full), "{} vs {}", rows(&light), rows(&full));
        assert!(light.coverage(200, 100) < full.coverage(200, 100));
        let mut odd = LiveStroke::new(params());
        odd.stamp(&pts, &[f32::NAN]);
        assert!(odd.alpha.iter().all(|v| v.is_finite()));
    }
}
