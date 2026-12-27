use super::*;
use lightcraft_develop::{DevelopSettings, MaskComponent};

fn frame(w: usize, h: usize) -> Frame {
    Frame::new(w, h, &DevelopSettings::default(), true)
}

#[test]
fn linear_gradient_ramps() {
    let f = frame(100, 50);
    let img = Rgb32f::new(100, 50);
    let l = Plane::new(100, 50);
    let a = shape_alpha(&MaskShape::Linear { start: Point::new(0.0, 0.0), end: Point::new(1.0, 0.0) }, &f, 100, 50, &img, &l, 0.0, None);
    assert!(a.get(1, 25) > 0.99 && a.get(98, 25) < 0.01);
    assert!((a.get(50, 25) - 0.5).abs() < 0.05);
}

#[test]
fn stored_segmentations_render_at_any_size_and_follow_the_crop() {
    // the left half selected, on a 16² logit grid
    let side = 16;
    let logits: Vec<f32> = (0..side * side).map(|i| if i % side < side / 2 { 12.0 } else { -12.0 }).collect();
    let seg = SegMask::from_logits(side, &logits);
    for shape in [
        MaskShape::Object { hint: vec![Point::new(0.25, 0.5)], exclude: vec![], seg: Some(seg.clone()), detail: vec![], edge: 0.0 },
        MaskShape::Prompt { text: "left".into(), seg: Some(seg.clone()), detail: vec![], edge: 0.0 },
    ] {
        for (w, h) in [(40, 20), (400, 200)] {
            let a = shape_alpha(&shape, &frame(w, h), w, h, &Rgb32f::new(w, h), &Plane::new(w, h), 0.0, None);
            assert!(a.get(1, h / 2) > 0.99 && a.get(w - 2, h / 2) < 0.01, "{w}×{h}");
            if w >= 400 {
                let soft = (0..w).filter(|x| (0.05..0.95).contains(&a.get(*x, h / 2))).count();
                assert!((2..30).contains(&soft), "an anti-aliased edge, not a ramp: {soft} px");
            }
        }
    }
    // cropped to the right half: nothing left selected
    let mut d = DevelopSettings::default();
    d.crop.geometry.rect = lightcraft_geom::Rect::from_center(Point::new(0.75, 0.5), 0.5, 1.0);
    let f = Frame::new(40, 20, &d, true);
    let shape = MaskShape::Prompt { text: "left".into(), seg: Some(seg), detail: vec![], edge: 0.0 };
    let a = shape_alpha(&shape, &f, 20, 20, &Rgb32f::new(20, 20), &Plane::new(20, 20), 0.0, None);
    assert!(a.data.iter().all(|v| *v < 0.05));
}

#[test]
fn detail_patches_replace_the_coarse_mask_inside_their_rectangle() {
    // coarse: nothing; a patch over the right half selects its own left half (x 0.5..0.75)
    let coarse = SegMask::from_logits(4, &[-12.0; 16]);
    let side = 16;
    let l: Vec<f32> = (0..side * side).map(|i| if i % side < side / 2 { 12.0 } else { -12.0 }).collect();
    let patch = SegMask::from_logits_in(side, &l, [0.5, 0.0, 1.0, 1.0]);
    let shape = MaskShape::Object { hint: vec![Point::new(0.6, 0.5)], exclude: vec![], seg: Some(coarse), detail: vec![patch], edge: 0.0 };
    let (w, h) = (200, 100);
    let a = shape_alpha(&shape, &frame(w, h), w, h, &Rgb32f::new(w, h), &Plane::new(w, h), 0.0, None);
    assert!(a.get(20, 50) < 0.01, "outside the patch: the coarse mask");
    assert!(a.get(120, 50) > 0.99, "inside the patch, its selected half");
    assert!(a.get(190, 50) < 0.01, "inside the patch, its unselected half");
}

#[test]
fn a_hostile_number_of_detail_patches_is_capped() {
    // built in memory (a deserialized document is capped already): only the first
    // MAX_DETAIL are decoded and sampled, so this needs 4 × 4 MB, not 20 000 × 4 MB
    let side = 1024;
    let l: Vec<f32> = vec![12.0; side * side];
    let patch = SegMask::from_logits_in(side, &l, [0.0, 0.0, 0.5, 1.0]);
    let shape = MaskShape::Object { hint: vec![Point::new(0.2, 0.5)], exclude: vec![], seg: None, detail: vec![patch; 20_000], edge: 0.0 };
    let (w, h) = (64, 32);
    let t = std::time::Instant::now();
    let a = shape_alpha(&shape, &frame(w, h), w, h, &Rgb32f::new(w, h), &Plane::new(w, h), 0.0, None);
    assert!(a.get(5, 16) > 0.99 && a.get(60, 16) < 0.01);
    assert!(t.elapsed() < std::time::Duration::from_secs(20), "{:?}", t.elapsed());
}

#[test]
fn the_edge_setting_hardens_or_feathers_the_transition() {
    let side = 16;
    let l: Vec<f32> = (0..side * side).map(|i| ((i % side) as f32 - 7.5) * -0.6).collect(); // a gentle ramp
    let seg = SegMask::from_logits(side, &l);
    let (w, h) = (400, 40);
    let soft_px = |edge: f64| {
        let shape = MaskShape::Prompt { text: "x".into(), seg: Some(seg.clone()), detail: vec![], edge };
        let a = shape_alpha(&shape, &frame(w, h), w, h, &Rgb32f::new(w, h), &Plane::new(w, h), 0.0, None);
        assert!(a.get(2, h / 2) > 0.9 && a.get(w - 3, h / 2) < 0.1, "still the same selection at {edge}");
        (0..w).filter(|x| (0.1..0.9).contains(&a.get(*x, h / 2))).count()
    };
    let (hard, plain, soft) = (soft_px(-100.0), soft_px(0.0), soft_px(100.0));
    assert!(hard < plain && plain < soft, "transition widths {hard} < {plain} < {soft}");
}

/// A dark disc (radius 0.3 of the frame) on a light background, `n × n`: the photo and its log
/// luminance, and a model's view of it on a `side²` grid (each cell's logit from how much of the
/// cell the disc covers, as a low-resolution segmenter sees it).
fn disc_scene(n: usize, side: usize) -> (Rgb32f, Plane, SegMask) {
    const R: f64 = 0.3;
    let dark = |x: f64, y: f64| (x - 0.5).hypot(y - 0.5) < R;
    let lum = |x: usize, y: usize| if dark((x as f64 + 0.5) / n as f64, (y as f64 + 0.5) / n as f64) { 0.05f32 } else { 0.6 };
    let img = Rgb32f::from_fn(n, n, |x, y| [lum(x, y); 3]);
    let log_l = img.map(crate::local::log_lum);
    let logits: Vec<f32> = (0..side * side)
        .map(|i| {
            let (cx, cy) = (i % side, i / side);
            let sub = 8;
            let cover = (0..sub * sub)
                .filter(|k| {
                    dark((cx as f64 + (k % sub) as f64 / sub as f64) / side as f64, (cy as f64 + (k / sub) as f64 / sub as f64) / side as f64)
                })
                .count() as f32
                / (sub * sub) as f32;
            12.0 * (2.0 * cover - 1.0)
        })
        .collect();
    (img, log_l, SegMask::from_logits(side, &logits))
}

/// Alpha along the disc's horizontal radius, `d` px outside (> 0) or inside (< 0) its edge.
fn across_disc_edge(a: &Plane, d: i32) -> f32 {
    let n = a.width;
    let edge = (0.8 * n as f64).round() as i32; // first background pixel on the right
    let x = if d > 0 { edge + d - 1 } else { edge + d };
    a.get(x as usize, n / 2)
}

/// Issue #3272: a mask from a low-resolution model grid spilled 1–2 px onto the background (a bright
/// outline once its Exposure was raised). Enlarged along the photo's edges, it is ≈ 0 one and two
/// pixels outside the subject, ≈ 1 inside, and exactly what it was away from the edge.
#[test]
fn ai_masks_follow_the_photos_edge_when_enlarged() {
    let (n, side) = (512, 32); // 16 px cells, as a 288² grid on a ~4600 px export
    let (img, log_l, seg) = disc_scene(n, side);
    let shape = MaskShape::Prompt { text: "disc".into(), seg: Some(seg), detail: vec![], edge: 0.0 };
    let f = frame(n, n);
    let a = shape_alpha(&shape, &f, n, n, &img, &log_l, 0.0, None);
    for d in [1, 2] {
        assert!(across_disc_edge(&a, d) < 0.05, "{d} px outside: {}", across_disc_edge(&a, d));
        assert!(across_disc_edge(&a, -d) > 0.95, "{d} px inside: {}", across_disc_edge(&a, -d));
    }
    // all around the disc, not only along one row
    let r_px = 0.3 * n as f64;
    for k in 0..64 {
        let t = k as f64 / 64.0 * std::f64::consts::TAU;
        let at = |r: f64| a.get((256.0 + r * t.cos()) as usize, (256.0 + r * t.sin()) as usize);
        assert!(at(r_px + 2.5) < 0.05 && at(r_px - 2.5) > 0.95, "at {t:.2} rad: {} / {}", at(r_px + 2.5), at(r_px - 2.5));
    }
    // away from the edge the selection is the plain sample of the grid, to the bit
    let flat = Plane::new(n, n);
    let plain = shape_alpha(&shape, &f, n, n, &img, &flat, 0.0, None);
    for (x, y) in [(256, 256), (200, 300), (10, 10), (500, 256), (256, 505)] {
        assert_eq!(a.get(x, y), plain.get(x, y), "({x}, {y})");
    }
}

/// Refine Edges on top of an enlarged AI mask: the second filter finds the edge already in place, so
/// there is no second halo and the edge doesn't move inwards.
#[test]
fn refine_edges_on_an_enlarged_ai_mask_neither_halos_nor_tightens() {
    let (n, side) = (512, 32);
    let (img, log_l, seg) = disc_scene(n, side);
    let f = frame(n, n);
    let mask = |refine: f64| Mask {
        components: vec![MaskComponent {
            from_stroke: false,
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Prompt { text: "disc".into(), seg: Some(seg.clone()), detail: vec![], edge: 0.0 },
        }],
        refine,
        ..Default::default()
    };
    let crossing = |a: &Plane| (0..n).rev().find(|x| a.get(*x, n / 2) > 0.5).unwrap_or(0);
    let plain = evaluate_one(&mask(0.0), &f, n, n, &img, &log_l, 0.0, None);
    for refine in [50.0, 100.0] {
        let a = evaluate_one(&mask(refine), &f, n, n, &img, &log_l, 0.0, None);
        for d in [1, 2] {
            assert!(across_disc_edge(&a, d) < 0.05, "refine {refine}, {d} px outside: {}", across_disc_edge(&a, d));
            assert!(across_disc_edge(&a, -d) > 0.95, "refine {refine}, {d} px inside: {}", across_disc_edge(&a, -d));
        }
        assert!(crossing(&a).abs_diff(crossing(&plain)) <= 1, "refine {refine}: edge at {} vs {}", crossing(&a), crossing(&plain));
    }
}

/// The window follows the grid, not the output: a preview and an export put the edge in the same
/// place of the photo (and on its edge).
#[test]
fn enlarged_ai_masks_put_the_edge_in_the_same_place_at_any_size() {
    let side = 32;
    let mut edges = Vec::new();
    for n in [256, 512, 1024] {
        let (img, log_l, seg) = disc_scene(n, side);
        let shape = MaskShape::Prompt { text: "disc".into(), seg: Some(seg), detail: vec![], edge: 0.0 };
        let a = shape_alpha(&shape, &frame(n, n), n, n, &img, &log_l, 0.0, None);
        // the edge's sub-pixel position along the row: the integral of alpha past the centre
        let covered: f32 = (n / 2..n).map(|x| a.get(x, n / 2)).sum();
        edges.push((n / 2) as f64 + covered as f64);
        let x = edges.last().copied().unwrap_or(0.0) / n as f64;
        assert!((x - 0.8).abs() < 1.0 / n as f64, "{n} px: edge at {x:.4} of the width, the disc's at 0.8");
    }
}

#[test]
fn ai_shapes_without_a_segmentation_select_nothing() {
    let f = frame(30, 30);
    let (img, l) = (Rgb32f::new(30, 30), Plane::new(30, 30));
    for shape in [
        MaskShape::Object { hint: vec![], exclude: vec![], seg: None, detail: vec![], edge: 0.0 },
        MaskShape::Prompt { text: "sky".into(), seg: None, detail: vec![], edge: 0.0 },
        MaskShape::Prompt {
            text: "sky".into(),
            seg: Some(SegMask { side: 4, data: "damaged!".into(), rect: None, grid: None }),
            detail: vec![],
            edge: 0.0,
        },
    ] {
        assert!(shape_alpha(&shape, &f, 30, 30, &img, &l, 0.0, None).data.iter().all(|v| *v == 0.0));
    }
}

#[test]
fn radial_inside_and_invert() {
    let f = frame(100, 100);
    let img = Rgb32f::new(100, 100);
    let l = Plane::new(100, 100);
    let shape = MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 0.2, ry: 0.2, angle: 0.0, feather: 20.0, invert: false };
    let a = shape_alpha(&shape, &f, 100, 100, &img, &l, 0.0, None);
    assert!(a.get(50, 50) > 0.99 && a.get(5, 5) < 0.01);
    let m = Mask { components: vec![MaskComponent { from_stroke: false, name: None, op: MaskOp::Add, invert: true, shape }], ..Default::default() };
    let e = evaluate(&[m], &f, 100, 100, &img, &l, 0.0, None);
    assert!(e[0].alpha.get(50, 50) < 0.01);
}

/// #1520: a caller that will not look past its own threshold builds to that threshold, not to
/// the stroke budget. Each segment here is admissible on its own and together they want far
/// more than any threshold the callers apply, which is the aggregate the issue describes
/// rather than one hostile segment.
#[test]
fn a_stroke_is_built_only_as_far_as_the_caller_will_look() {
    let f = frame(4000, 4000);
    // Twenty long sweeps across the output: tens of thousands of dabs between them.
    let points: Vec<Point> =
        (0..20).map(|i| if i % 2 == 0 { Point::new(0.02, 0.02 + i as f64 * 0.04) } else { Point::new(0.98, 0.02 + i as f64 * 0.04) }).collect();
    let s = BrushStroke { points, size: 0.002, feather: 50.0, flow: 100.0, density: 100.0, ..Default::default() };

    let whole = brush_dabs(&s, &f, 4000, 4000);
    assert!(whole.dabs.len() > 20_000, "the stroke really is large: {}", whole.dabs.len());
    assert!(whole.dabs.len() <= MAX_STROKE_DABS);

    // Each caller gets what it asked for and no more, however large the stroke is. 4097 and
    // 200_001 are what the GPU path and the Auto Mask spot window now ask for.
    for max in [1usize, 2, 4097, 200_001] {
        let got = brush_dabs_within(&s, &f, 4000, 4000, max);
        assert!(got.dabs.len() <= max, "asked for at most {max}, built {}", got.dabs.len());
        assert_eq!(got.r, whole.r, "the brush itself is unchanged");
    }

    // A budget the stroke never reaches changes nothing: it only ever truncates.
    let generous = brush_dabs_within(&s, &f, 4000, 4000, whole.dabs.len() + 1000);
    assert_eq!(generous.dabs, whole.dabs, "an unreached budget leaves the stroke alone");

    // The guarantee the callers rely on: a result short of the budget was never truncated,
    // so it is the stroke itself. Both callers ask for one more than they will accept, so
    // anything they keep is identical to what they drew before this change, and anything
    // truncated is something they were going to reject anyway.
    //
    // A truncated one is not a prefix: running out of room makes a segment lay its remaining
    // dabs further apart rather than stop mid-segment, which is how `push_dabs_counted`
    // already behaved at MAX_STROKE_DABS. That only ever reaches a caller that rejects it.
    let cut = brush_dabs_within(&s, &f, 4000, 4000, 500);
    assert_eq!(cut.dabs.len(), 500, "a stroke past the budget fills it exactly");
    for max in [700usize, 5_000, whole.dabs.len()] {
        let got = brush_dabs_within(&s, &f, 4000, 4000, max);
        if got.dabs.len() < max {
            assert_eq!(got.dabs, whole.dabs, "a result short of its budget is the whole stroke");
        }
    }
}

/// Issue #517: dabs along a long segment (a fast stroke: two pointer samples far apart) are at
/// most [`dab_spacing`] apart, painting dab by dab (the live stroke) or the whole path at once
/// (the committed one).
#[test]
fn a_long_segment_gets_dabs_at_most_the_spacing_apart() {
    let r = 12.0;
    let pts = [Point::new(10.0, 20.0), Point::new(610.0, 260.0), Point::new(611.0, 260.0), Point::new(40.0, 400.0)];
    let mut live = Vec::new();
    let mut prev = None;
    for q in pts {
        if push_dabs(&mut live, prev, q, r) {
            prev = Some(q);
        }
    }
    assert!(live.len() > 3 * 600 / 12, "{} dabs", live.len());
    assert!(live.windows(2).all(|w| w[0].dist(w[1]) <= dab_spacing(r) + 1e-9));
    assert_eq!(live.first(), pts.first());
    assert_eq!(live.last(), pts.last());
    // the committed stroke places the same dabs (in output pixels; this frame maps 1:1 scaled)
    let (w, h) = (1000, 500);
    let f = frame(w, h);
    let stroke = BrushStroke { points: pts.map(|p| Point::new(p.x / w as f64, p.y / h as f64)).to_vec(), ..Default::default() };
    let committed = brush_dabs(&stroke, &f, w, h);
    let mut again = Vec::new();
    let mut prev = None;
    for p in &stroke.points {
        let q = f.norm_to_out(w, h).apply(*p);
        if push_dabs(&mut again, prev, q, committed.r) {
            prev = Some(q);
        }
    }
    assert_eq!(committed.dabs, again);
    assert!(committed.dabs.windows(2).all(|w| w[0].dist(w[1]) <= dab_spacing(committed.r) + 1e-9));
    // a huge segment lays only its end point, so many of them add one dab each instead of
    // filling the stroke budget with intermediate dabs
    let mut big = Vec::new();
    let mut at = Point::new(0.0, 0.0);
    for i in 0..5 {
        let q = Point::new(if i % 2 == 0 { 1e12 } else { 0.0 }, 0.0);
        if push_dabs(&mut big, Some(at), q, 1.0) {
            at = q;
        }
    }
    assert_eq!(big.len(), 5, "an extreme segment lays no intermediate dabs");
    let mut spent = MAX_STROKE_DABS;
    assert!(!push_dabs_counted(&mut big, &mut spent, Some(at), Point::new(5.0, 5.0), 1.0), "a full stroke takes no more");
    // a hostile segment places no in-between dabs
    let mut v = Vec::new();
    assert!(!push_dabs(&mut v, Some(Point::new(f64::NAN, 0.0)), Point::new(1.0, 1.0), r));
    assert!(!push_dabs(&mut v, None, Point::new(f64::INFINITY, 1.0), r));
    push_dabs(&mut v, Some(Point::new(0.0, 0.0)), Point::new(1e300, 1.0), 0.0);
    assert!(v.len() <= 1_000_002, "{}", v.len());
}

#[test]
fn oversized_brush_segments_skip_intermediate_dabs() {
    let mut dabs = vec![Point::new(10.0, 10.0)];
    let far = Point::new(10_000_000.0, 10.0);
    assert!(push_dabs(&mut dabs, Some(Point::new(10.0, 10.0)), far, 2.0));
    assert_eq!(dabs.len(), 2, "an extreme segment must not allocate a million intermediate dabs");
    assert_eq!(dabs.last(), Some(&far));

    // Ordinary feathered-brush paths still get overlapping dabs and their endpoint.
    let mut regular = vec![Point::new(10.0, 10.0)];
    let end = Point::new(30.0, 10.0);
    assert!(push_dabs(&mut regular, Some(Point::new(10.0, 10.0)), end, 4.0));
    assert_eq!(regular.len(), 21);
    assert_eq!(regular.last(), Some(&end));
    assert!(regular.windows(2).all(|pair| pair[0].dist(pair[1]) <= dab_spacing(4.0)));
}

/// A temporary output buffer must spend the same stroke budget as a retained one.
#[test]
fn incremental_dab_buffers_share_the_stroke_budget() {
    let points = [Point::new(20.0, 20.0), Point::new(80.0, 20.0), Point::new(200.0, 80.0), Point::new(21.0, 20.0)];
    let mut retained = Vec::new();
    let mut streamed = Vec::new();
    let mut retained_count = MAX_STROKE_DABS - 3;
    let mut streamed_count = retained_count;
    let mut prev = None;
    for q in points {
        let mut chunk = Vec::new();
        let accepted = push_dabs_counted(&mut retained, &mut retained_count, prev, q, 10.0);
        assert_eq!(accepted, push_dabs_counted(&mut chunk, &mut streamed_count, prev, q, 10.0));
        streamed.extend(chunk);
        if accepted {
            prev = Some(q);
        }
    }
    assert_eq!(retained, streamed);
    assert_eq!(retained.len(), 3);
    assert_eq!(retained_count, MAX_STROKE_DABS);
    assert_eq!(streamed_count, retained_count);
    assert_eq!(prev, Some(points[1]));
    assert!(!retained.contains(&points[2]));
    assert!(!retained.contains(&points[3]));
}

/// Pen pressure scales each dab's radius and flow; a stroke without pressure data paints as before, and hostile
/// pressures (NaN, out of range, a short list) neither panic nor paint more than full pressure.
#[test]
fn pen_pressure_scales_dab_size_and_flow() {
    let (w, h) = (400, 100);
    let f = frame(w, h);
    let img = Rgb32f::new(w, h);
    let l = Plane::new(w, h);
    let line = vec![Point::new(0.1, 0.5), Point::new(0.9, 0.5)];
    let alpha = |pressure: Vec<f32>| {
        let s = BrushStroke { points: line.clone(), size: 0.05, feather: 0.0, flow: 100.0, pressure, ..Default::default() };
        shape_alpha(&MaskShape::Brush { strokes: vec![s] }, &f, w, h, &img, &l, 0.0, None)
    };
    let full = alpha(vec![]);
    assert_eq!(full.data, alpha(vec![1.0, 1.0]).data, "full pressure is no pressure");
    // light at the start, full at the end: thin and faint on the left, as wide as the brush on the right
    let ramp = alpha(vec![0.1, 1.0]);
    let width = |a: &Plane, x: usize| (0..h).filter(|y| a.get(x, *y) > 0.01).count();
    assert!(width(&ramp, 60) < width(&full, 60) / 2, "{} vs {}", width(&ramp, 60), width(&full, 60));
    assert!(width(&ramp, 350) + 2 >= width(&full, 350));
    assert!(ramp.get(60, 50) < full.get(60, 50) + 1e-6);
    let faint = alpha(vec![0.2]);
    assert!(faint.data.iter().zip(&full.data).all(|(a, b)| *a <= *b + 1e-6), "never more than full pressure");
    assert!(faint.get(200, 50) > 0.0 && faint.get(200, 50) < full.get(200, 50));
    for hostile in [vec![f32::NAN, f32::INFINITY], vec![-3.0], vec![0.5; 10_000]] {
        let a = alpha(hostile);
        assert!(a.data.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)));
    }
    assert_eq!(pressure_radius(10.0, f32::NAN), 10.0);
    assert_eq!(pressure_radius(10.0, 0.0), 1.0);
    assert_eq!(pressure_flow(0.8, 2.0), 0.8);
}

#[test]
fn brush_and_subtract() {
    let f = frame(200, 100);
    let img = Rgb32f::new(200, 100);
    let l = Plane::new(200, 100);
    let stroke = BrushStroke { points: vec![Point::new(0.1, 0.5), Point::new(0.9, 0.5)], size: 0.05, ..Default::default() };
    let erase = BrushStroke { points: vec![Point::new(0.5, 0.5)], size: 0.05, erase: true, feather: 0.0, ..Default::default() };
    let m = Mask {
        components: vec![MaskComponent {
            from_stroke: false,
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Brush { strokes: vec![stroke, erase] },
        }],
        ..Default::default()
    };
    let e = evaluate(&[m], &f, 200, 100, &img, &l, 0.0, None);
    let a = &e[0].alpha;
    assert!(a.get(40, 50) > 0.9, "{}", a.get(40, 50));
    assert!(a.get(100, 50) < 0.05, "erased centre {}", a.get(100, 50));
    assert!(a.get(40, 5) < 0.01);
}

/// A saved whole-mask complement stays last until another component is added.
/// Exercise both component inversions independently of both mask inversions.
#[test]
fn visible_selection_algebra_at_fractional_coverage() {
    let f = frame(8, 8);
    let img = Rgb32f::new(8, 8);
    let l = Plane::new(8, 8);
    let gradient =
        |end, invert, op| MaskComponent { from_stroke: false, name: None, op, invert, shape: MaskShape::Linear { start: Point::new(0.0, 0.0), end } };
    let x = Point::new(1.0, 0.0);
    let y = Point::new(0.0, 1.0);
    let eval = |m: &Mask| evaluate_one(m, &f, 8, 8, &img, &l, 0.0, None).data;
    let combine = |op, a: f32, c: f32| match op {
        MaskOp::Add => a.max(c),
        MaskOp::Subtract => a * (1.0 - c),
        MaskOp::Intersect => a * c,
    };
    let flip = |b, v: f32| if b { 1.0 - v } else { v };
    for old_op in [MaskOp::Add, MaskOp::Subtract, MaskOp::Intersect] {
        for op in [MaskOp::Add, MaskOp::Subtract, MaskOp::Intersect] {
            for bits in 0..32 {
                let flag = |i: u32| bits & (1 << i) != 0;
                let mut m =
                    Mask { components: vec![gradient(x, flag(0), MaskOp::Add), gradient(y, flag(1), old_op)], invert: flag(2), ..Default::default() };
                let old = eval(&m);
                m.append_component(gradient(x, flag(3), op));
                m.invert = flag(4);
                m.adjust.amount = 65.0;
                for (i, got) in eval(&m).into_iter().enumerate() {
                    let a = 1.0 - smooth(0.0, 1.0, ((i % 8) as f32 + 0.5) / 8.0);
                    let b = 1.0 - smooth(0.0, 1.0, ((i / 8) as f32 + 0.5) / 8.0);
                    let before = flip(flag(2), combine(old_op, flip(flag(0), a), flip(flag(1), b)));
                    assert_eq!(old[i], before);
                    let expected = flip(flag(4), combine(op, before, flip(flag(3), a))) * 0.65;
                    assert!((got - expected).abs() < 1e-6, "{old_op:?} {op:?} {bits} {i}: {got} vs {expected}");
                }
            }
        }
    }
}

/// Review of #5582 (round 12): an inverted mask with no shapes selects the whole frame, and the first shape appended
/// to it combines with that full selection by its operation: Add keeps it full, Intersect gives the shape's coverage
/// and Subtract its complement, at fractional coverage (gradient samples at 0.25 and 0.75 among them). Before, the
/// shape was used as is under the whole-mask inversion, so every operation gave 1 - c.
#[test]
fn the_first_shape_on_an_inverted_empty_mask_combines_with_the_whole_frame() {
    let f = frame(8, 8);
    let img = Rgb32f::new(8, 8);
    let l = Plane::new(8, 8);
    let gradient = |op| MaskComponent {
        from_stroke: false,
        name: None,
        op,
        invert: false,
        shape: MaskShape::Linear { start: Point::new(0.0, 0.0), end: Point::new(1.0, 0.0) },
    };
    let coverage = evaluate_one(&Mask { components: vec![gradient(MaskOp::Add)], ..Default::default() }, &f, 8, 8, &img, &l, 0.0, None).data;
    for c in [0.25, 0.75] {
        assert!(coverage.iter().any(|v| (v - c).abs() < 0.1), "the gradient has a sample near {c}: {coverage:?}");
    }
    for (op, expected) in [(MaskOp::Add, (|_| 1.0) as fn(f32) -> f32), (MaskOp::Intersect, |c| c), (MaskOp::Subtract, |c| 1.0 - c)] {
        let mut m = Mask::default();
        m.toggle_invert();
        m.append_component(gradient(op));
        assert!(!m.invert && m.inverted_prefixes == [0].into(), "{op:?}: the inversion is before the first shape: {m:?}");
        let got = evaluate_one(&m, &f, 8, 8, &img, &l, 0.0, None).data;
        for (g, c) in got.iter().zip(&coverage) {
            assert!((g - expected(*c)).abs() < 1e-6, "{op:?} at coverage {c}: {g} vs {}", expected(*c));
        }
    }
}

/// Review of #5582 d7, finding 2: Invert, a shape, Invert, a Subtract shape selects nothing (the whole frame, all of
/// it, its complement, minus the second). Deleting the first shape cancels the two inversions around it; what is left
/// still starts from that empty selection and subtracts from it, so it selects nothing, not the second shape.
#[test]
fn deleting_the_shape_between_two_inversions_at_the_start_keeps_the_selection() {
    let f = frame(8, 8);
    let (img, l) = (Rgb32f::new(8, 8), Plane::new(8, 8));
    let radial = |op| MaskComponent {
        from_stroke: false,
        name: None,
        op,
        invert: false,
        shape: MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 0.3, ry: 0.3, angle: 0.0, feather: 0.0, invert: false },
    };
    let mut m = Mask::default();
    m.toggle_invert();
    m.append_component(radial(MaskOp::Add));
    m.toggle_invert();
    m.append_component(radial(MaskOp::Subtract));
    let sum = |m: &Mask| evaluate_one(m, &f, 8, 8, &img, &l, 0.0, None).data.iter().sum::<f32>();
    assert_eq!(sum(&m), 0.0);
    m.remove_component(0);
    assert_eq!(m.inverted_prefixes, [0, 0].into(), "two Inverts came before the shape left: {m:?}");
    assert_eq!(sum(&m), 0.0, "{m:?}");
}

/// Review of #5582 d8, finding 1: radial A, Invert, radial B, Invert, radial C Subtract. Deleting A and B leaves "Invert,
/// Invert, C Subtract", which selects nothing, in either order. Before, deleting B first cancelled its two Inverts
/// between the shapes without a trace, and deleting A then left C used as is: the mask selected C.
#[test]
fn deleting_two_shapes_in_either_order_leaves_the_same_selection() {
    let f = frame(8, 8);
    let (img, l) = (Rgb32f::new(8, 8), Plane::new(8, 8));
    let radial = |op, x| MaskComponent {
        from_stroke: false,
        name: None,
        op,
        invert: false,
        shape: MaskShape::Radial { center: Point::new(x, 0.5), rx: 0.3, ry: 0.3, angle: 0.0, feather: 0.0, invert: false },
    };
    let mut m = Mask::default();
    m.append_component(radial(MaskOp::Add, 0.3));
    m.toggle_invert();
    m.append_component(radial(MaskOp::Add, 0.5));
    m.toggle_invert();
    m.append_component(radial(MaskOp::Subtract, 0.7));
    let sum = |m: &Mask| evaluate_one(m, &f, 8, 8, &img, &l, 0.0, None).data.iter().sum::<f32>();
    let (mut a_first, mut b_first) = (m.clone(), m);
    a_first.remove_component(0);
    a_first.remove_component(0);
    b_first.remove_component(1);
    b_first.remove_component(0);
    assert_eq!(a_first, b_first);
    assert_eq!(sum(&a_first), 0.0, "{a_first:?}");
}

use proptest::strategy::Strategy as _;

/// A step of [`a_mask_renders_what_its_list_says_through_any_edits`], on the mask and on its model.
#[derive(Clone, Debug)]
enum Step {
    /// Invert Mask.
    Invert,
    /// Add a shape (one of three gradients) with its operation and its own inversion.
    Shape(usize, MaskOp, bool),
    /// Delete a shape (its index, modulo the number of shapes).
    Remove(usize),
    /// Duplicate a shape (likewise).
    Duplicate(usize),
    /// The mask through its JSON, as a paste, a preset or a merge brings it (`DevelopSettings::from_untrusted_json`).
    Paste,
}

/// An item of the list a mask is in the model of `lightcraft_develop::Inversions`.
#[derive(Clone, Debug)]
enum Item {
    Invert,
    Shape(usize, MaskOp, bool),
}

/// The model's list after `step`, written as `Inversions` says: Invert Mask adds or takes away an Invert after the
/// last shape (only how many there are, odd or even, counts there); a shape is added at the end; a deleted shape leaves
/// the list without it; a duplicate comes right after its shape; a paste changes nothing.
fn model(list: &mut Vec<Item>, step: &Step) {
    let shapes: Vec<usize> = list.iter().enumerate().filter(|(_, it)| matches!(it, Item::Shape(..))).map(|(i, _)| i).collect();
    match step {
        Step::Invert => match list.last() {
            Some(Item::Invert) => drop(list.pop()),
            _ => list.push(Item::Invert),
        },
        Step::Shape(k, op, inv) => list.push(Item::Shape(*k, *op, *inv)),
        Step::Remove(j) if !shapes.is_empty() => {
            list.remove(shapes[j % shapes.len()]);
        }
        Step::Duplicate(j) if !shapes.is_empty() => {
            let at = shapes[j % shapes.len()];
            let copy = list[at].clone();
            list.insert(at + 1, copy);
        }
        Step::Remove(_) | Step::Duplicate(_) | Step::Paste => {}
    }
    // the Inverts after the last shape: only odd or even
    let trailing = list.iter().rev().take_while(|it| matches!(it, Item::Invert)).count();
    list.truncate(list.len() - trailing);
    if trailing % 2 == 1 {
        list.push(Item::Invert);
    }
}

/// What the model's list selects: read from the empty selection, each Invert complements what is built so far and each
/// shape combines with it by its operation, except a first shape no Invert came before, which is used as is.
fn selection(list: &[Item], planes: &[Vec<f32>; 3]) -> Vec<f32> {
    let mut a = vec![0.0f32; planes[0].len()];
    let (mut first, mut inverted) = (true, false);
    for it in list {
        match it {
            Item::Invert => {
                a.iter_mut().for_each(|v| *v = 1.0 - *v);
                inverted = true;
            }
            Item::Shape(k, op, inv) => {
                for (v, &c) in a.iter_mut().zip(&planes[*k]) {
                    let c = if *inv { 1.0 - c } else { c };
                    *v = match op {
                        _ if first && !inverted => c,
                        MaskOp::Add => v.max(c),
                        MaskOp::Subtract => *v * (1.0 - c),
                        MaskOp::Intersect => *v * c,
                    };
                }
                first = false;
            }
        }
    }
    a
}

/// A step, `building` (Invert and shapes) or changing (mostly deletes, with Invert, shapes, duplicates and pastes
/// between them).
fn any_step(building: bool) -> proptest::strategy::BoxedStrategy<Step> {
    use proptest::strategy::Just;
    let op = proptest::prop_oneof![Just(MaskOp::Add), Just(MaskOp::Subtract), Just(MaskOp::Intersect)];
    let shape = (0..3usize, op, proptest::bool::ANY).prop_map(|(k, op, inv)| Step::Shape(k, op, inv));
    if building {
        return proptest::prop_oneof![Just(Step::Invert), shape].boxed();
    }
    proptest::prop_oneof![
        2 => Just(Step::Invert),
        2 => shape,
        6 => (0..8usize).prop_map(Step::Remove),
        1 => (0..8usize).prop_map(Step::Duplicate),
        1 => Just(Step::Paste),
    ]
    .boxed()
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig { cases: 1024, ..Default::default() })]
    /// Review of #5582 d7 and d8: a mask built and changed by any steps (shapes of each operation, inverted or not,
    /// Invert Mask, any number of deletes in any order, duplicates and pastes between them) renders, after every step,
    /// what the model's list says (`lightcraft_develop::Inversions`), at fractional coverage.
    #[test]
    fn a_mask_renders_what_its_list_says_through_any_edits(
        built in proptest::collection::vec(any_step(true), 1..10),
        changed in proptest::collection::vec(any_step(false), 1..12),
    ) {
        use proptest::prelude::*;
        let steps = [built, changed].concat();
        let f = frame(8, 8);
        let (img, l) = (Rgb32f::new(8, 8), Plane::new(8, 8));
        let ends = [Point::new(1.0, 0.0), Point::new(0.0, 1.0), Point::new(1.0, 1.0)];
        let component = |k: usize, op, invert| MaskComponent {
            from_stroke: false,
            name: None,
            op,
            invert,
            shape: MaskShape::Linear { start: Point::new(0.0, 0.0), end: ends[k] },
        };
        let eval = |m: &Mask| evaluate_one(m, &f, 8, 8, &img, &l, 0.0, None).data;
        let planes = [0, 1, 2].map(|k| eval(&Mask { components: vec![component(k, MaskOp::Add, false)], ..Default::default() }));
        let (mut m, mut list) = (Mask::default(), Vec::new());
        for (i, step) in steps.iter().enumerate() {
            let n = m.components.len();
            match *step {
                Step::Invert => m.toggle_invert(),
                Step::Shape(k, op, inv) => m.append_component(component(k, op, inv)),
                Step::Remove(j) if n > 0 => m.remove_component(j % n),
                Step::Duplicate(j) if n > 0 => m.duplicate_component(j % n),
                Step::Paste => {
                    let settings = lightcraft_develop::DevelopSettings { masks: vec![m.clone()], ..Default::default() };
                    let pasted = lightcraft_develop::DevelopSettings::from_untrusted_json(&settings.to_json()).unwrap();
                    prop_assert_eq!(&pasted.masks[0], &m, "a paste keeps the mask as it is");
                    m = pasted.masks[0].clone();
                }
                Step::Remove(_) | Step::Duplicate(_) => {}
            }
            model(&mut list, step);
            let (got, want) = (eval(&m), selection(&list, &planes));
            let close = got.len() == want.len() && got.iter().zip(&want).all(|(g, w)| (g - w).abs() < 1e-6);
            prop_assert!(close, "after step {} of {:?}: {:?} renders {:?}, the list {:?} says {:?}", i, steps, m, got, list, want);
        }
    }
}

/// #518: holding the brush still adds no coverage. A press plus any number of stationary
/// pointer samples paints exactly the single dab of the press, whatever the frame rate.
#[test]
fn holding_the_brush_still_adds_no_coverage() {
    let (w, h) = (200, 100);
    let f = frame(w, h);
    let img = Rgb32f::new(w, h);
    let l = Plane::new(w, h);
    let p = Point::new(0.5, 0.5);
    let spot = |samples: usize, flow: f64| {
        let s = BrushStroke { points: vec![p; samples], size: 0.1, feather: 80.0, flow, ..Default::default() };
        shape_alpha(&MaskShape::Brush { strokes: vec![s] }, &f, w, h, &img, &l, 0.0, None)
    };
    for flow in [100.0, 40.0] {
        let press = spot(1, flow);
        // the feathered edge is soft to begin with
        let edge = press.get(100 + 14, 50);
        assert!(edge > 0.05 && edge < 0.6, "flow {flow}: edge {edge}");
        for n in [2, 5, 60, 600] {
            let held = spot(n, flow);
            assert!(held.data == press.data, "flow {flow}: {n} stationary samples hardened the edge {edge} → {}", held.get(100 + 14, 50));
        }
    }
    let s = BrushStroke { points: vec![p; 60], size: 0.1, ..Default::default() };
    assert_eq!(brush_dabs(&s, &f, w, h).dabs.len(), 1, "one dab for the press");
    // a stroke that pauses partway lays the same dabs as one that doesn't
    let (a, b) = (Point::new(0.2, 0.5), Point::new(0.8, 0.5));
    let paused = BrushStroke { points: vec![a, p, p, p, p, b], flow: 30.0, ..Default::default() };
    let smooth = BrushStroke { points: vec![a, p, b], flow: 30.0, ..Default::default() };
    assert_eq!(brush_dabs(&paused, &f, w, h).dabs, brush_dabs(&smooth, &f, w, h).dabs);
}

/// A straight Feather 0 stroke of radius 20 px along row 50 of a 400 × 100 frame on `process`.
fn straight_stroke(process: lightcraft_develop::Process, flow: f64, points: Vec<Point>) -> Plane {
    let (w, h) = (400, 100);
    let d = DevelopSettings { process: process.version(), ..Default::default() };
    let f = Frame::new(w, h, &d, true);
    let s = BrushStroke { points, size: 0.05, feather: 0.0, flow, ..Default::default() };
    shape_alpha(&MaskShape::Brush { strokes: vec![s] }, &f, w, h, &Rgb32f::new(w, h), &Plane::new(w, h), 0.0, None)
}

/// Process V15: Flow is the coverage a stroke adds per brush radius it travels, as Lightroom
/// Classic's strokes measure on a grey card (Feather 0, straight strokes, #4045): a point the brush
/// passes over for a length `L` is covered by `1 − (1 − flow)^(L / r)`, so the centre of a stroke
/// (L = 2 r) by 41 % at Flow 25, 76 % at 50 and fully at 100 (Lightroom), and a point 0.6 radii off
/// the centre line less. Process V14 adds the flow per dab, r/4 apart: 90 % at Flow 25.
#[test]
fn flow_is_coverage_per_radius_travelled_as_in_lightroom() {
    use lightcraft_develop::Process;
    let line = vec![Point::new(0.1, 0.5), Point::new(0.9, 0.5)];
    for (flow, lightroom) in [(25.0, 0.41), (50.0, 0.76), (100.0, 1.0)] {
        let a = straight_stroke(Process::V15, flow, line.clone());
        let keep = 1.0 - flow as f32 / 100.0;
        let centre = a.get(200, 50);
        assert!((centre - (1.0 - keep.powi(2))).abs() < 0.03, "Flow {flow}: centre {centre}");
        assert!((centre - lightroom).abs() < 0.05, "Flow {flow}: Lightroom covers {lightroom}, here {centre}");
        // pixel row 62 is 12.5 px = 0.625 r off the line, under the brush for 2·√(1 − 0.625²) radii
        let chord = 2.0 * (1.0 - 0.625f32 * 0.625).sqrt();
        let off = a.get(200, 62);
        assert!((off - (1.0 - keep.powf(chord))).abs() < 0.05, "Flow {flow}: 0.6 r off the line {off}");
        assert!(off <= centre + 1e-6);
    }
    let old = straight_stroke(Process::V14, 25.0, line).get(200, 50);
    assert!(old > 0.85, "V14 keeps the flow per dab: {old}");
}

/// Process V15: a stroke covers the same however densely its samples lie (a slow drag samples
/// every pixel, a fast one far apart); before V15 a slow stroke laid more dabs and built up more.
#[test]
fn flow_does_not_depend_on_how_fast_the_stroke_was_painted() {
    use lightcraft_develop::Process;
    let fast = vec![Point::new(0.1, 0.5), Point::new(0.9, 0.5)];
    // one sample per output pixel
    let slow: Vec<Point> = (40..=360).map(|x| Point::new(x as f64 / 400.0, 0.5)).collect();
    let (f, s) = (straight_stroke(Process::V15, 25.0, fast.clone()).get(200, 50), straight_stroke(Process::V15, 25.0, slow.clone()).get(200, 50));
    assert!((f - s).abs() < 0.02, "fast {f} vs slow {s}");
    let (f8, s8) = (straight_stroke(Process::V14, 25.0, fast).get(200, 50), straight_stroke(Process::V14, 25.0, slow).get(200, 50));
    assert!(s8 > f8, "before V15 a slow stroke builds up more: {f8} vs {s8}");
}

/// A click (one dab) paints its flow on every process; Flow 100 paints fully.
#[test]
fn a_click_paints_its_flow() {
    use lightcraft_develop::Process;
    for p in [Process::V14, Process::V15] {
        let a = straight_stroke(p, 40.0, vec![Point::new(0.5, 0.5)]);
        assert!((a.get(200, 50) - 0.4).abs() < 1e-4, "{p:?}: {}", a.get(200, 50));
    }
    assert_eq!(travel_flow(1.0, 0.25, 1.0), 1.0);
    assert_eq!(travel_flow(0.0, 1.0, 1.0), 0.0);
    assert_eq!(travel_flow(f32::NAN, 1.0, 1.0), 0.0);
    assert!((travel_flow(0.25, 1.0, 1.0) - 0.25).abs() < 1e-6, "one radius adds the flow");
    assert!((travel_flow(0.25, 0.0, 0.0) - 0.25).abs() < 1e-6, "a degenerate radius counts one radius");
    assert!((travel_flow(0.25, f64::INFINITY, 1.0) - 0.25).abs() < 1e-6);
    assert!(travel_flow(0.25, 1e12, 1.0) > 0.999 && travel_flow(0.25, 1e12, 1.0) <= 1.0);
    assert!(travel_flow(0.25, -5.0, 1.0) == 0.0, "no distance adds nothing");
}

/// Flow builds up by passes: going back over an area in the same stroke adds coverage.
#[test]
fn a_second_pass_builds_up_with_low_flow() {
    let (w, h) = (200, 100);
    let f = frame(w, h);
    let img = Rgb32f::new(w, h);
    let l = Plane::new(w, h);
    let (a, b) = (Point::new(0.2, 0.5), Point::new(0.8, 0.5));
    let paint = |points: Vec<Point>| {
        let s = BrushStroke { points, size: 0.05, feather: 50.0, flow: 20.0, ..Default::default() };
        shape_alpha(&MaskShape::Brush { strokes: vec![s] }, &f, w, h, &img, &l, 0.0, None)
    };
    let once = paint(vec![a, b]);
    let twice = paint(vec![a, b, a]);
    let thrice = paint(vec![a, b, a, b]);
    let (o, t, th) = (once.get(100, 50), twice.get(100, 50), thrice.get(100, 50));
    assert!(o > 0.05 && o < 0.99, "one pass {o}");
    assert!(t > o + 0.02 && th > t + 0.01, "passes build up: {o} → {t} → {th}");
}

#[test]
fn auto_mask_stops_at_edges() {
    // dark left half, bright right half; a stroke along the boundary, centred on the dark side
    let (w, h) = (200, 100);
    let f = frame(w, h);
    let img = Rgb32f::from_fn(w, h, |x, _| if x < 100 { [0.03; 3] } else { [0.6, 0.5, 0.4] });
    let l = img.map(crate::local::log_lum);
    let stroke = |auto_mask| BrushStroke {
        points: vec![Point::new(0.47, 0.2), Point::new(0.47, 0.8)],
        size: 0.08,
        feather: 0.0,
        auto_mask,
        ..Default::default()
    };
    let comp = |auto| MaskShape::Brush { strokes: vec![stroke(auto)] };
    let plain = shape_alpha(&comp(false), &f, w, h, &img, &l, 0.0, None);
    let auto = shape_alpha(&comp(true), &f, w, h, &img, &l, 0.0, None);
    // without Auto Mask the brush spills over the edge; with it, it stays on the dark side
    assert!(plain.get(105, 50) > 0.9, "{}", plain.get(105, 50));
    assert!(auto.get(105, 50) < 0.05, "spill {}", auto.get(105, 50));
    assert!(auto.get(110, 50) < 0.02);
    assert!(auto.get(90, 50) > 0.9, "painted side {}", auto.get(90, 50));
    assert!(auto.get(99, 50) > 0.8, "up to the edge {}", auto.get(99, 50));
    // on a flat area Auto Mask paints like the plain brush
    let flat = Rgb32f::from_fn(w, h, |_, _| [0.2; 3]);
    let fl = flat.map(crate::local::log_lum);
    let a = shape_alpha(&comp(true), &f, w, h, &flat, &fl, 0.0, None);
    let b = shape_alpha(&comp(false), &f, w, h, &flat, &fl, 0.0, None);
    assert!((a.get(94, 50) - b.get(94, 50)).abs() < 0.02, "{} vs {}", a.get(94, 50), b.get(94, 50));
}

/// Refine Edges: a soft mask over a hard edge in the photo snaps to that edge.
#[test]
fn refine_edges_follows_the_photo() {
    let (w, h) = (120usize, 80usize);
    // left half dark, right half bright
    let img = Rgb32f::from_fn(w, h, |x, _| if x < 60 { [0.05; 3] } else { [0.6; 3] });
    let log_l = Plane::from_fn(w, h, |x, _| if x < 60 { (0.05f32).log2() } else { (0.6f32).log2() });
    let f = Frame::new(w, h, &Default::default(), true);
    let soft = Mask {
        components: vec![MaskComponent {
            from_stroke: false,
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Linear { start: Point::new(0.75, 0.5), end: Point::new(0.25, 0.5) },
        }],
        ..Default::default()
    };
    let refined = Mask { refine: 100.0, ..soft.clone() };
    let step = |m: &Mask| {
        let a = evaluate_one(m, &f, w, h, &img, &log_l, 0.0, None);
        a.data[40 * w + 63] - a.data[40 * w + 56]
    };
    let (plain, sharp) = (step(&soft), step(&refined));
    assert!(sharp > plain * 1.5 && sharp > 0.1, "the edge in the mask follows the photo's: {plain} → {sharp}");
}

/// Issue #157: a colour-range sample of one flat patch must not select a clearly different
/// patch. The two patches are the ones from the report (sRGB 120,150,155 and 200,198,195),
/// sampled the way `mask.sampleColor` does (3×3 mean of the selection-space OkLab).
#[test]
fn color_range_keeps_to_the_sampled_colour() {
    use lightcraft_color::{REC2020, SRGB, transfer::decode_srgb8};
    let (w, h) = (120usize, 40usize);
    let m = SRGB.to_space(&REC2020);
    let patch = |rgb: [u8; 3]| m.apply_f32(rgb.map(decode_srgb8));
    let (left, right) = (patch([120, 150, 155]), patch([200, 198, 195]));
    let img = Rgb32f::from_fn(w, h, |x, _| if x < 60 { left } else { right });
    let log_l = img.map(crate::local::log_lum);
    let f = Frame::new(w, h, &Default::default(), true);
    let mut sample = [0f64; 3];
    for y in 19..=21 {
        for x in 29..=31 {
            let lab = lightcraft_color::perceptual::oklab_from_2020(tonemap_for_select(img.data[y * w + x]));
            for k in 0..3 {
                sample[k] += lab[k] as f64 / 9.0;
            }
        }
    }
    let alpha = |refine| {
        let shape = MaskShape::ColorRange { samples: vec![sample], refine };
        let a = shape_alpha(&shape, &f, w, h, &img, &log_l, 0.0, None);
        (a.get(30, 20), a.get(90, 20))
    };
    for refine in [0.0, 50.0, 85.0] {
        let (l, r) = alpha(refine);
        assert!(l > 0.95, "refine {refine}: sampled patch {l}");
        assert!(r < 0.05, "refine {refine}: other patch {r}");
    }
    // Refine 100 reaches furthest (the grey is ~0.063 away, the fade ends at 0.075), but the
    // other patch stays mostly out
    let (l, r) = alpha(100.0);
    assert!(l > 0.95 && r < 0.3, "refine 100: {l} vs {r}");
}

/// A half-resolution matte selecting the left `frac` of a `w × h` source.
fn left_matte(w: usize, h: usize, frac: f64) -> Image<u8> {
    Image::from_fn(w / 2, h / 2, |x, _| if (x as f64 + 0.5) < frac * (w / 2) as f64 { 255 } else { 0 })
}

/// The Sky mask follows the source's sky matte where it has one (here: the bottom-left of a
/// uniformly bright blue photo, where the heuristic sees no sky, and not its top right, where
/// it does), through user orientation, at any output size; without one it keeps the heuristic.
#[test]
fn sky_uses_the_sources_matte() {
    let (w, h) = (200, 100);
    let img = Rgb32f::filled(w, h, [0.5, 0.7, 1.4]);
    let l = img.map(crate::local::log_lum);
    let mut mattes = Mattes::default();
    mattes.push(MatteKind::Sky, left_matte(w, h, 0.5));
    let f = frame(w, h);
    let heuristic = shape_alpha(&MaskShape::Sky, &f, w, h, &img, &l, 0.0, None);
    let matte = shape_alpha(&MaskShape::Sky, &f, w, h, &img, &l, 0.0, Some(&mattes));
    assert!(heuristic.get(150, 5) > 0.9 && heuristic.get(25, 90) < 0.1, "{} {}", heuristic.get(150, 5), heuristic.get(25, 90));
    assert!(matte.get(150, 5) < 0.01 && matte.get(25, 90) > 0.99, "{} {}", matte.get(150, 5), matte.get(25, 90));
    // mattes of other kinds leave the heuristic alone
    let mut hair = Mattes::default();
    hair.push(MatteKind::Hair, left_matte(w, h, 0.5));
    assert_eq!(shape_alpha(&MaskShape::Sky, &f, w, h, &img, &l, 0.0, Some(&hair)), heuristic);
    // rotated 90° clockwise, the source's left half is the top half; a preview and a larger
    // render agree
    let s = lightcraft_develop::DevelopSettings { orientation: Orientation::Rotate90, ..Default::default() };
    let f = Frame::new(w, h, &s, true);
    for (ow, oh) in [(100, 200), (25, 50)] {
        let small = Rgb32f::filled(ow, oh, [0.5, 0.7, 1.4]);
        let a = shape_alpha(&MaskShape::Sky, &f, ow, oh, &small, &small.map(crate::local::log_lum), 0.0, Some(&mattes));
        let at = |x: f64, y: f64| a.get((x * ow as f64) as usize, (y * oh as f64) as usize);
        assert!(at(0.5, 0.2) > 0.99 && at(0.5, 0.8) < 0.01, "{ow}×{oh}: {} {}", at(0.5, 0.2), at(0.5, 0.8));
    }
}

/// Subject, Background and People use person mattes: the whole person is the union of the
/// parts; a People part without a matte keeps the heuristic.
#[test]
fn people_and_subject_use_person_mattes() {
    let (w, h) = (200, 100);
    let img = Rgb32f::filled(w, h, [0.2; 3]);
    let l = img.map(crate::local::log_lum);
    let mut mattes = Mattes::default();
    mattes.push(MatteKind::Skin, left_matte(w, h, 0.25));
    let right: Image<u8> = Image::from_fn(w / 2, h / 2, |x, _| if x >= 75 { 255 } else { 0 });
    mattes.push(MatteKind::Hair, right);
    let f = frame(w, h);
    let eval = |shape: &MaskShape| shape_alpha(shape, &f, w, h, &img, &l, 0.0, Some(&mattes));
    let subject = eval(&MaskShape::Subject);
    assert!(subject.get(10, 50) > 0.99 && subject.get(190, 50) > 0.99 && subject.get(100, 50) < 0.01);
    let background = eval(&MaskShape::Background);
    assert!(background.get(100, 50) > 0.99 && background.get(10, 50) < 0.01);
    let hair = eval(&MaskShape::People { person: 0, parts: vec!["Hair".into()] });
    assert!(hair.get(190, 50) > 0.99 && hair.get(10, 50) < 0.01);
    let lips = MaskShape::People { person: 0, parts: vec!["Lips".into()] };
    assert_eq!(eval(&lips), shape_alpha(&lips, &f, w, h, &img, &l, 0.0, None));
}

/// A thousand two-point strokes, each a sweep far past the photo that lays most of a stroke's
/// own budget: the mask shares one budget across its strokes, so it renders in moments rather
/// than building and visiting most of a billion dabs.
#[test]
fn many_far_flung_strokes_share_one_dab_budget() {
    let (w, h) = (64, 64);
    let s = BrushStroke { points: vec![Point::new(-4000.0, 0.5), Point::new(4000.0, 0.5)], size: 0.05, ..Default::default() };
    assert!(brush_dabs(&s, &frame(w, h), w, h).dabs.len() > 500_000, "each stroke alone is large");
    let strokes = vec![s; 1000];
    let t = std::time::Instant::now();
    let mut out = Plane::new(w, h);
    assert!(rasterize_brush(&strokes, &frame(w, h), None, &mut out).is_some());
    assert!(t.elapsed().as_secs() < 30, "took {:?}", t.elapsed());
    assert!(out.data.iter().any(|&v| v > 0.0), "the strokes crossing the photo still paint it");
}

/// Past the shared dab budget a brush mask is an error for the caller, not a mask missing its later (erase) strokes.
#[test]
fn an_over_budget_brush_mask_is_reported() {
    let (w, h) = (64, 64);
    let far = BrushStroke { points: vec![Point::new(-4000.0, 0.5), Point::new(4000.0, 0.5)], size: 0.05, ..Default::default() };
    let near = BrushStroke { points: vec![Point::new(0.1, 0.1), Point::new(0.9, 0.9)], size: 0.05, ..Default::default() };
    assert!(!brush_over_budget(std::slice::from_ref(&near), &frame(w, h), w, h));
    assert!(brush_over_budget(&vec![far; 10], &frame(w, h), w, h));
}

/// Strokes that fill the budget exactly are not over it; one more dab is.
#[test]
fn a_brush_mask_that_exactly_fills_the_budget_is_not_over_it() {
    let (w, h) = (64, 64);
    let stroke = |x: f64| BrushStroke { points: vec![Point::new(0.0, 0.5), Point::new(x, 0.5)], size: 0.05, ..Default::default() };
    // a stroke whose dab count divides the budget evenly
    let (s, m) = (0..14_000)
        .map(|i| stroke(6.0 + f64::from(i) * 0.001))
        .map(|s| {
            let m = brush_dabs(&s, &frame(w, h), w, h).dabs.len();
            (s, m)
        })
        .find(|(_, m)| *m >= 500 && MAX_STROKE_DABS.is_multiple_of(*m))
        .expect("a stroke whose dabs divide the budget");
    let k = MAX_STROKE_DABS / m;
    assert!(!brush_over_budget(&vec![s.clone(); k], &frame(w, h), w, h), "{k} strokes of {m} dabs fill the budget exactly");
    assert!(brush_over_budget(&vec![s; k + 1], &frame(w, h), w, h), "one more stroke is over it");
}

#[test]
fn the_evaluated_mask_count_is_bounded_by_the_alpha_plane_memory() {
    let fr = |w: f64, h: f64| Frame::new(w as usize, h as usize, &Default::default(), true);
    // a 24 MP render keeps a couple of dozen planes, a 100 MP one fewer, and a huge one a single plane
    let n = max_masks(&fr(6000.0, 4000.0), 6000, 4000);
    assert!(n >= 16 && n as u64 * 6000 * 4000 * 4 <= MAX_ALPHA_BYTES);
    let n = max_masks(&fr(10_000.0, 10_000.0), 10_000, 10_000);
    assert!(n >= 1 && n as u64 * 10_000 * 10_000 * 4 <= MAX_ALPHA_BYTES);
    assert_eq!(max_masks(&fr(20_000.0, 20_000.0), 20_000, 20_000), 1);
    assert_eq!(max_masks(&fr(30_000.0, 30_000.0), 30_000, 30_000), 1);
    assert!(max_masks(&fr(1.0, 1.0), 1, 1) >= 1000);
    assert!(max_masks(&fr(1.0, 1.0), 0, 0) >= 1);
}

#[test]
fn a_window_applies_the_same_masks_as_the_full_frame() {
    let f = Frame::new(6000, 4000, &Default::default(), true);
    let full = max_masks(&f, 6000, 4000);
    let win = f.window(6000, 4000, crate::PixelWindow { x: 0, y: 0, w: 600, h: 400 });
    assert_eq!(max_masks(&win, 600, 400), full);
}

#[test]
fn a_preview_applies_the_same_masks_as_the_full_export() {
    let f = Frame::new(6000, 4000, &Default::default(), true);
    let export = max_masks(&f, 6000, 4000);
    // downscaled preview of the full-resolution source
    assert_eq!(max_masks(&f, 1600, 1067), export);
    // proxy whose rounded aspect differs from the original (2560x1707 vs 5016x3344: 32 vs 31 if rounded)
    let orig = Frame::new(5016, 3344, &Default::default(), true);
    let orig_cap = max_masks(&orig, 5016, 3344);
    let proxy = crate::frame_for(
        &Rgb32f::new(2560, 1707),
        &crate::SourceInfo { native_long: Some(5016), native_size: Some((5016, 3344)), ..Default::default() },
        &Default::default(),
        true,
    );
    assert_eq!(max_masks(&proxy, 2560, 1707), orig_cap);
    // fallback when a caller only supplies native_long
    let proxy_long =
        crate::frame_for(&Rgb32f::new(1600, 1067), &crate::SourceInfo { native_long: Some(6000), ..Default::default() }, &Default::default(), true);
    assert_eq!(max_masks(&proxy_long, 1600, 1067), export);
    // an upscaled render still obeys the alpha-plane memory budget
    let upscaled = max_masks(&f, 12_000, 8000);
    assert!(upscaled < export && upscaled as u64 * 12_000 * 8000 * 4 <= MAX_ALPHA_BYTES);
}

#[test]
fn evaluate_caps_visible_masks_at_max_masks() {
    let win = Frame::new(13_000, 13_000, &Default::default(), true).window(13_000, 13_000, crate::PixelWindow { x: 0, y: 0, w: 4, h: 4 });
    let shape = MaskShape::Linear { start: Point::new(0.0, 0.0), end: Point::new(1.0, 0.0) };
    let mut masks = vec![
        Mask {
            id: 100,
            visible: false,
            components: vec![MaskComponent { from_stroke: false, name: None, op: MaskOp::Add, invert: false, shape: shape.clone() }],
            ..Default::default()
        },
        Mask { id: 101, visible: true, components: Vec::new(), ..Default::default() },
    ];
    for id in 1..=20u32 {
        masks.push(Mask {
            id,
            visible: true,
            components: vec![MaskComponent { from_stroke: false, name: None, op: MaskOp::Add, invert: false, shape: shape.clone() }],
            ..Default::default()
        });
    }
    let img = Rgb32f::new(4, 4);
    let log_l = Plane::new(4, 4);
    let out = evaluate(&masks, &win, 4, 4, &img, &log_l, 0.0, None);
    let ids: Vec<u32> = out.iter().map(|e| e.id).collect();
    // three 13,000 x 13,000 planes fit the budget, a fourth does not
    assert_eq!(ids, vec![1, 2, 3]);
}

/// The render's mask evaluation through the alpha cache keeps to the same budget as [`evaluate`]:
/// it evaluates, and the cache then holds, only the first [`max_masks`] masks.
#[test]
fn evaluate_cached_caps_visible_masks_at_max_masks() {
    let win = Frame::new(13_000, 13_000, &Default::default(), true).window(13_000, 13_000, crate::PixelWindow { x: 0, y: 0, w: 4, h: 4 });
    let shape = MaskShape::Linear { start: Point::new(0.0, 0.0), end: Point::new(1.0, 0.0) };
    let masks: Vec<Mask> = (1..=20u32)
        .map(|id| Mask {
            id,
            components: vec![MaskComponent { from_stroke: false, name: None, op: MaskOp::Add, invert: false, shape: shape.clone() }],
            ..Default::default()
        })
        .collect();
    let (img, log_l) = (Rgb32f::new(4, 4), Plane::new(4, 4));
    let want: Vec<u32> = evaluate(&masks, &win, 4, 4, &img, &log_l, 0.0, None).iter().map(|e| e.id).collect();
    assert!(want.len() < masks.len(), "the budget must cut this list");
    let mut cache = AlphaCache::default();
    let keys = AlphaKeys { geo: 1, image: 2 };
    // a cold cache, then a warm one
    for _ in 0..2 {
        let out = evaluate_cached(&masks, &win, (&img, &log_l), 0.0, None, keys, &mut cache);
        assert_eq!(out.iter().map(|e| e.id).collect::<Vec<_>>(), want);
        assert_eq!(cache.len(), want.len());
    }
}

#[test]
fn intersect_first_component_selects_its_shape() {
    let f = frame(100, 100);
    let img = Rgb32f::new(100, 100);
    let l = Plane::new(100, 100);
    let shape = MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 0.2, ry: 0.2, angle: 0.0, feather: 20.0, invert: false };
    let m = Mask {
        components: vec![MaskComponent { from_stroke: false, name: None, op: MaskOp::Intersect, invert: false, shape }],
        ..Default::default()
    };
    let a = evaluate_one(&m, &f, 100, 100, &img, &l, 0.0, None);
    assert!(a.get(50, 50) > 0.99 && a.get(5, 5) < 0.01, "intersect first: {} {}", a.get(50, 50), a.get(5, 5));
}

/// A straight stroke of radius 20 px along y = 50 of a 400 × 100 frame on `process`.
fn feathered_stroke(process: lightcraft_develop::Process, flow: f64, feather: f64) -> Plane {
    feathered_stroke_on(&DevelopSettings { process: process.version(), ..Default::default() }, flow, feather)
}

/// [`feathered_stroke`] on settings that were saved and reopened.
fn feathered_stroke_on(d: &DevelopSettings, flow: f64, feather: f64) -> Plane {
    let (w, h) = (400, 100);
    let f = Frame::new(w, h, d, true);
    let s = BrushStroke { points: vec![Point::new(0.1, 0.5), Point::new(0.9, 0.5)], size: 0.05, feather, flow, ..Default::default() };
    shape_alpha(&MaskShape::Brush { strokes: vec![s] }, &f, w, h, &Rgb32f::new(w, h), &Plane::new(w, h), 0.0, None)
}

/// Process V16: at Flow 100 a stroke's edge falls off over the feather exactly as one dab's does;
/// V1 to V15 accumulate the soft edges of overlapping dabs (r/4 apart) into a nearly hard one.
#[test]
fn a_stroke_is_feathered_as_one_dab_is() {
    use lightcraft_develop::Process;
    let r = 20.0;
    for feather in [100.0, 50.0] {
        let hard = r * (1.0 - feather / 100.0);
        let new = feathered_stroke(Process::V16, 100.0, feather);
        let old = feathered_stroke(Process::V15, 100.0, feather);
        // rows below the line: pixel centre y + 0.5 is that far from it
        for row in 50..72 {
            let dd = row as f64 + 0.5 - 50.0;
            let want = dab_alpha(dd, r, hard);
            let got = new.get(200, row);
            assert!((got - want).abs() < 0.02, "Feather {feather}: {dd} px off the line, {got} where one dab paints {want}");
            assert!(old.get(200, row) >= got - 1e-6, "V15 is never the softer");
        }
        // halfway out at Feather 100 one dab paints 0.5; V15's stroke about 0.9
        if feather == 100.0 {
            assert!((new.get(200, 60) - 0.5).abs() < 0.05, "{}", new.get(200, 60));
            assert!(old.get(200, 60) > 0.85, "V15 keeps its hard edge: {}", old.get(200, 60));
        }
    }
}

/// Process V16 below Flow 100: the centre builds up by Flow per radius travelled whatever the
/// feather, as a hard brush's does under V15 (`1 − (1 − flow)²` for a straight stroke, 44 % at Flow 25,
/// as Lightroom Classic measures, #4045), and the feather shapes only the edge. Under V15 a soft
/// brush's falloff also weakened its centre (25 % at Flow 25), as each dab's flow was scaled by it.
#[test]
fn below_full_flow_the_centre_builds_up_whatever_the_feather_and_the_edge_falls_off() {
    use lightcraft_develop::Process;
    for flow in [25.0, 50.0] {
        let new = feathered_stroke(Process::V16, flow, 100.0);
        let hard = feathered_stroke(Process::V16, flow, 0.0);
        let want = 1.0 - (1.0 - flow as f32 / 100.0).powi(2);
        let n = new.get(200, 50);
        assert!((n - want).abs() < 0.03, "Flow {flow}: centre {n}, {want} by Flow per radius travelled");
        assert!((n - hard.get(200, 50)).abs() < 0.03, "Flow {flow}: as a hard brush's centre");
        for row in 51..72 {
            assert!(new.get(200, row) <= new.get(200, row - 1) + 1e-6, "Flow {flow}: falls off away from the line (row {row})");
            assert!(new.get(200, row) <= hard.get(200, row) + 1e-6, "Flow {flow}: never more than the hard brush (row {row})");
        }
    }
    let old = feathered_stroke(Process::V15, 25.0, 100.0).get(200, 50);
    assert!(old < 0.3, "V15's soft brush is weaker at its centre: {old}");
}

/// A hard brush (Feather 0) paints the same on V15 and V16.
#[test]
fn a_hard_brush_is_unchanged_by_the_stroke_feather() {
    use lightcraft_develop::Process;
    for flow in [25.0, 100.0] {
        assert_eq!(feathered_stroke(Process::V16, flow, 0.0).data, feathered_stroke(Process::V15, flow, 0.0).data, "Flow {flow}");
    }
}

/// Process V16: a dab with no Flow (pen pressure 0) neither builds up nor sets the edge.
#[test]
fn a_dab_with_no_flow_shapes_nothing() {
    let (mut build, mut edge) = (0.2, 0.3);
    feather_dab(&mut build, &mut edge, 1.0, 0.0);
    assert_eq!((build, edge), (0.2, 0.3));
    feather_dab(&mut build, &mut edge, 0.6, 0.5);
    assert!((build - 0.6).abs() < 1e-6 && (edge - 0.6).abs() < 1e-6, "{build} {edge}");
}

/// An Auto Mask stroke keeps V15's accumulation on V16: its edge follows the photo, not the feather.
#[test]
fn an_auto_mask_stroke_keeps_v9_accumulation() {
    use lightcraft_develop::Process;
    let (w, h) = (400, 100);
    let img = Rgb32f::new(w, h);
    let paint = |p: Process| {
        let d = DevelopSettings { process: p.version(), ..Default::default() };
        let f = Frame::new(w, h, &d, true);
        let s = BrushStroke {
            points: vec![Point::new(0.1, 0.5), Point::new(0.9, 0.5)],
            size: 0.05,
            feather: 100.0,
            auto_mask: true,
            ..Default::default()
        };
        assert!(!brush_dabs(&s, &f, w, h).feather_by_stroke);
        shape_alpha(&MaskShape::Brush { strokes: vec![s] }, &f, w, h, &img, &Plane::new(w, h), 0.0, None)
    };
    assert_eq!(paint(Process::V16).data, paint(Process::V15).data);
}

#[test]
fn local_auto_mask_keeps_the_full_frame_filter_fringe_when_painting_and_erasing() {
    let (w, h) = (157, 113);
    let f = frame(w, h);
    let img = Rgb32f::from_fn(w, h, |x, y| {
        let l = 0.1 + (y % 9) as f32 * 0.002;
        if x % 23 < 12 { [l, l, l * 1.1] } else { [l * 1.2, l, l] }
    });
    let guide = img.map(crate::local::log_lum);
    for (points, erase) in [
        (vec![Point::new(0.57, 0.39)], false),
        (vec![Point::new(0.01, 0.98)], true),
        ((0..9).map(|i| Point::new(if i % 2 == 0 { 0.43 } else { 0.61 }, 0.39)).collect(), false),
    ] {
        let dense = points.len() > 1;
        let stroke = BrushStroke { points, size: 0.065, feather: 30.0, auto_mask: true, erase, ..Default::default() };
        let bd = brush_dabs(&stroke, &f, w, h);
        if dense {
            let (left, top, right, bottom) = stroke_bounds(&bd, w, h);
            assert!(bd.dabs.len() as f64 * bd.r * bd.r > ((right - left) * (bottom - top)) as f64);
        }
        let raw = Plane::from_fn(w, h, |x, y| {
            let pixel = Point::new(x as f64 + 0.5, y as f64 + 0.5);
            bd.dabs.iter().enumerate().fold(0.0, |alpha, (k, &centre)| {
                let reference = dab_pixel(centre, w, h);
                let (r, hard, flow) = bd.dab(k);
                let sim = auto_similarity(guide.get(x, y), chromaticity(img.get(x, y)), guide.data[reference], chromaticity(img.data[reference]));
                accumulate(alpha, dab_alpha(pixel.dist(centre), r, hard) * sim, flow, bd.density)
            })
        });
        let (sigma, eps) = auto_refine(bd.r);
        let refined = guided_cross(&guide, &raw, sigma, eps);
        let mut actual = Plane::filled(w, h, if erase { 1.0 } else { 0.0 });
        assert!(rasterize_brush(&[stroke], &f, Some((&img, &guide)), &mut actual).is_some());
        for ((&paint, q), a) in raw.data.iter().zip(refined.data).zip(actual.data) {
            let coverage = paint.max(q);
            let expected = if erase { 1.0 - coverage } else { coverage };
            // Cropping changes where the Gaussian running sums start.
            assert!((a - expected).abs() < 5e-5, "dense={dense}, erase={erase}: {a} versus {expected}");
        }
    }
}

/// Process V16's edge plane covers only the stroke's bounds: a stroke across the corner of the
/// frame and one in the middle paint as a full-frame plane would (nothing outside the bounds).
#[test]
fn the_stroke_bounds_hold_every_dab() {
    let (w, h) = (400, 100);
    let d = DevelopSettings::default();
    let f = Frame::new(w, h, &d, true);
    for points in [vec![Point::new(-0.05, -0.1), Point::new(0.1, 0.2)], vec![Point::new(0.4, 0.5), Point::new(0.6, 0.55)]] {
        let s = BrushStroke { points, size: 0.05, feather: 100.0, ..Default::default() };
        let bd = brush_dabs(&s, &f, w, h);
        let (x0, y0, x1, y1) = stroke_bounds(&bd, w, h);
        assert!(x0 <= x1 && y0 <= y1 && x1 <= w && y1 <= h);
        let a = shape_alpha(&MaskShape::Brush { strokes: vec![s] }, &f, w, h, &Rgb32f::new(w, h), &Plane::new(w, h), 0.0, None);
        for y in 0..h {
            for x in 0..w {
                if !(x0..x1).contains(&x) || !(y0..y1).contains(&y) {
                    assert_eq!(a.get(x, y), 0.0, "({x}, {y}) outside {:?}", (x0, y0, x1, y1));
                }
            }
        }
        assert!(a.data.iter().any(|v| *v > 0.5), "it painted");
    }
    assert_eq!(stroke_bounds(&brush_dabs(&BrushStroke::default(), &f, w, h), w, h), (0, 0, 0, 0), "no dabs");
}

/// A saved photo keeps its brush look: strokes saved on V8 (or 9), V10 (11, 12), V13 or V14 reopen
/// on that process and render Flow per dab with every dab's falloff accumulated, as before V15; V15
/// keeps the accumulated edge; only V16 feathers the stroke as one dab.
#[test]
fn a_saved_process_keeps_its_brush_look() {
    let saved = |n: u32| DevelopSettings::from_json(&serde_json::json!({ "process": n })).unwrap();
    for (flow, feather) in [(100.0, 100.0), (25.0, 100.0), (50.0, 60.0)] {
        let before = feathered_stroke_on(&saved(14), flow, feather);
        for n in [8, 9, 10, 11, 12, 13] {
            assert_eq!(feathered_stroke_on(&saved(n), flow, feather).data, before.data, "saved V{n}: Flow {flow}, Feather {feather}");
        }
        let per_radius = feathered_stroke_on(&saved(15), flow, feather);
        let by_stroke = feathered_stroke_on(&saved(16), flow, feather);
        if flow < 100.0 {
            assert_ne!(per_radius.data, before.data, "V15 builds up Flow per radius travelled (Flow {flow})");
        }
        assert_ne!(by_stroke.data, per_radius.data, "V16 feathers the stroke (Flow {flow}, Feather {feather})");
    }
}

/// The alpha cache's key changes with everything an alpha is evaluated from (a stale key would
/// put a stale mask on screen), and not with the mask's other sliders.
#[test]
fn alpha_keys_change_with_every_input_of_the_alpha() {
    let keys = AlphaKeys { geo: 1, image: 2 };
    let comp = |shape| MaskComponent { from_stroke: false, name: None, op: MaskOp::Add, invert: false, shape };
    let one = |shape| Mask { components: vec![comp(shape)], ..Default::default() };
    let radial = one(MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 0.3, ry: 0.2, angle: 0.0, feather: 50.0, invert: false });
    let lum = one(MaskShape::LuminanceRange { lo: 0.3, hi: 0.7, lo_feather: 0.1, hi_feather: 0.1 });
    let key = |m: &Mask| alpha_key(m, keys, 0.0);
    // a stored segmentation of the same size with other logits
    let object = |v: f32| {
        let seg = Some(SegMask::from_logits(4, &[v; 16]));
        one(MaskShape::Object { hint: vec![Point::new(0.5, 0.5)], exclude: vec![], seg, detail: vec![], edge: 0.0 })
    };
    assert_ne!(key(&object(4.0)), key(&object(-4.0)));
    // a stored segmentation follows the photo's edges (#3272): it reads the image, not the exposure
    let seg = Some(SegMask::from_logits(4, &[4.0; 16]));
    let prompt = one(MaskShape::Prompt { text: "sky".into(), seg, detail: vec![], edge: 0.0 });
    for m in [&object(4.0), &prompt] {
        assert_ne!(alpha_key(m, AlphaKeys { image: 4, ..keys }, 0.0), key(m), "{:?}", m.components[0].shape);
        assert_eq!(alpha_key(m, keys, 1.0), key(m));
    }
    let empty = one(MaskShape::Prompt { text: "sky".into(), seg: None, detail: vec![], edge: 0.0 });
    assert_eq!(alpha_key(&empty, AlphaKeys { image: 4, ..keys }, 0.0), key(&empty), "nothing computed yet reads nothing");
    let edits: [fn(&mut Mask); 8] = [
        |m| m.refine = 10.0,
        // (#3550: under a warp, the same coordinates on the photo and on the corrected frame differ)
        |m| m.on_photo = !m.on_photo,
        |m| m.invert = true,
        |m| m.adjust.amount = 50.0,
        |m| m.components[0].invert = true,
        |m| m.components[0].op = MaskOp::Intersect,
        |m| {
            if let MaskShape::Radial { feather, .. } = &mut m.components[0].shape {
                *feather = 50.5;
            }
        },
        |m| {
            let shape = MaskShape::Linear { start: Point::new(0.0, 0.0), end: Point::new(0.0, 1.0) };
            m.components.push(MaskComponent { from_stroke: false, name: None, op: MaskOp::Subtract, invert: false, shape });
        },
    ];
    for (i, edit) in edits.iter().enumerate() {
        let mut m = radial.clone();
        edit(&mut m);
        assert_ne!(key(&m), key(&radial), "edit {i}");
    }
    let mut m = radial.clone();
    (m.id, m.name, m.adjust.exposure, m.adjust.clarity) = (9, "Renamed".into(), 1.0, 30.0);
    // (a component's name: `evaluate_one` never reads it)
    m.components[0].name = Some("Renamed component".into());
    assert_eq!(key(&m), key(&radial));
    // the frame for every mask; the image and the exposure for the masks that read them
    let (other_geo, other_image) = (AlphaKeys { geo: 3, ..keys }, AlphaKeys { image: 4, ..keys });
    let refined = Mask { refine: 40.0, ..radial.clone() };
    for m in [&radial, &lum, &refined] {
        assert_ne!(alpha_key(m, other_geo, 0.0), key(m));
    }
    assert_eq!((alpha_key(&radial, other_image, 0.0), alpha_key(&radial, keys, 1.0)), (key(&radial), key(&radial)));
    assert_ne!(alpha_key(&lum, other_image, 0.0), key(&lum));
    assert_ne!(alpha_key(&lum, keys, 1.0), key(&lum));
    assert_ne!(alpha_key(&refined, other_image, 0.0), key(&refined));
    assert_eq!(alpha_key(&refined, keys, 1.0), key(&refined));
}

/// Alphas are only handed back to a render with the segmentation mattes they were evaluated
/// with (another photo's mattes, or none, start empty).
#[test]
fn alpha_cache_is_tied_to_the_mattes() {
    let (a, b) = (Arc::new(Mattes::default()), Arc::new(Mattes::default()));
    let mut c = AlphaCache::<Plane>::default();
    c.keep(Some(&a), vec![(1, Arc::new(Plane::new(2, 2)))]);
    assert!(c.clone().take(Some(&b)).is_empty());
    assert!(c.clone().take(None).is_empty());
    assert_eq!(c.take(Some(&a)).len(), 1);
    assert!(c.is_empty());
}

/// Strokes saved without the ⇧-click line mark (every saved erase and paint stroke) render exactly as before lines
/// combined by their own rule: each stroke combines with the brush in turn, by its rule; and an erase line's pieces
/// combine once (#5582).
#[test]
fn unmarked_strokes_combine_one_by_one_and_an_erase_line_once() {
    let (w, h) = (48, 32);
    let f = frame(w, h);
    let stroke = |x: f64, size: f64, flow: f64, erase: bool, accumulate: bool| BrushStroke {
        points: vec![Point::new(x, 0.5), Point::new(x + 0.15, 0.55)],
        size,
        feather: 70.0,
        flow,
        erase,
        accumulate,
        ..BrushStroke::default()
    };
    let strokes = vec![
        stroke(0.1, 0.4, 100.0, false, false),
        stroke(0.3, 0.12, 40.0, true, false),
        stroke(0.35, 0.12, 50.0, true, false),
        stroke(0.4, 0.15, 60.0, false, false),
        stroke(0.45, 0.12, 40.0, false, true),
        stroke(0.5, 0.12, 40.0, false, true),
        stroke(0.55, 0.12, 30.0, true, false),
    ];
    let alone = |s: &BrushStroke| {
        let mut p = Plane::new(w, h);
        let paint = BrushStroke { erase: false, accumulate: false, joins_previous: false, ..s.clone() };
        assert!(rasterize_brush(&[paint], &f, None, &mut p).is_some());
        p.data
    };
    let mut want = vec![0f32; w * h];
    for s in &strokes {
        for (o, a) in want.iter_mut().zip(alone(s)) {
            *o = match s.rule() {
                StrokeRule::Max => o.max(a),
                StrokeRule::Erase => *o * (1.0 - a),
                StrokeRule::Add => *o + a - *o * a,
            };
        }
    }
    let mut got = Plane::new(w, h);
    assert!(rasterize_brush(&strokes, &f, None, &mut got).is_some());
    assert!(got.data.iter().zip(&want).all(|(g, w)| g.to_bits() == w.to_bits()), "unmarked strokes render as before");
    // the two erases as pieces of one line: what their maximum takes, once
    let mut line = strokes.clone();
    line[2].joins_previous = true;
    let mut got = Plane::new(w, h);
    assert!(rasterize_brush(&line[..3], &f, None, &mut got).is_some());
    let (paint, a, b) = (alone(&line[0]), alone(&line[1]), alone(&line[2]));
    let overlap = (0..w * h).filter(|&i| a[i] > 0.05 && b[i] > 0.05 && paint[i] > 0.5).count();
    assert!(overlap > 0, "the erases overlap on paint");
    for i in 0..w * h {
        let once = paint[i] * (1.0 - a[i].max(b[i]));
        assert!((got.data[i] - once).abs() < 1e-6, "pixel {i}: {} against {once}", got.data[i]);
    }
}
