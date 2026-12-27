use super::*;
use crate::{OutputDepth, OutputSpace, PixelWindow, Proof};
use lightcraft_geom::Point;

fn source() -> Arc<Rgb32f> {
    Arc::new(Rgb32f::from_fn(128, 32, |x, y| {
        let v = 0.01 + x as f32 / 500.0;
        [v, v * (0.3 + y as f32 / 50.0), v * 0.4]
    }))
}
fn bent() -> Vec<Point> {
    vec![Point::new(0.0, 0.04), Point::new(0.25, 0.65), Point::new(1.0, 0.95)]
}
fn sample(s: &DevelopSettings, ch: CurveInput) -> Rendered {
    render(&source(), &SourceInfo::default(), s, &RenderRequest::fit(128, 32), None, ch).unwrap()
}

#[test]
fn input_follows_exposure_but_not_its_own_curve_or_later_curves() {
    let base = DevelopSettings::default();
    for ch in [CurveInput::Parametric, CurveInput::Master, CurveInput::Red, CurveInput::Green, CurveInput::Blue] {
        let mut s = base.clone();
        if ch != CurveInput::Parametric {
            s.curve.lights = 45.0;
        }
        if !matches!(ch, CurveInput::Parametric | CurveInput::Master) {
            s.curve.master = bent();
        }
        let before = sample(&s, ch).histogram;
        let key = ch.settings_key(&s);
        if ch == CurveInput::Parametric {
            s.curve.shadows = 65.0;
            s.curve.split_mid = 60.0;
        }
        if matches!(ch, CurveInput::Parametric | CurveInput::Master) {
            s.curve.master = bent();
        }
        s.curve.red = bent();
        s.curve.green = bent();
        s.curve.blue = bent();
        s.curve.refine_saturation = 0.0;
        s.grain.amount = 90.0;
        assert_eq!(sample(&s, ch).histogram, before, "own and later curves: {ch:?}");
        assert_eq!(ch.settings_key(&s), key, "do not rerender for this curve's drag: {ch:?}");
        s.light.exposure = 1.0;
        assert_ne!(sample(&s, ch).histogram, before, "upstream exposure: {ch:?}");
        assert_ne!(ch.settings_key(&s), key);
    }
    let mut changed = base.clone();
    changed.curve.master = bent();
    let req = RenderRequest::fit(128, 32);
    let a = crate::render(&source(), &SourceInfo::default(), &base, &req);
    let b = crate::render(&source(), &SourceInfo::default(), &changed, &req);
    assert_ne!(a.histogram, b.histogram, "the separate output histogram must follow the curve");
    assert_ne!(a.image, b.image);
}

/// Up to V17 the curves act on the encoded output, so a curve's input is the output of its predecessors. (V18:
/// `v18_samples_where_the_curve_stage_reads_not_after_the_colour_tools`.)
#[test]
fn each_curve_sees_exactly_its_predecessors_including_profile_contributions() {
    let mut s = DevelopSettings { process: lightcraft_develop::Process::V17.version(), ..DevelopSettings::default() };
    s.profile.id = "lc.film.golden-hour".into();
    s.curve.shadows = 45.0;
    s.curve.master = bent();
    s.curve.red = vec![Point::new(0.0, 0.0), Point::new(0.6, 0.2), Point::new(1.0, 1.0)];
    s.curve.green = bent();
    s.curve.blue = bent();
    let req = RenderRequest::fit(128, 32);
    let mut images = Vec::new();
    for ch in [CurveInput::Parametric, CurveInput::Master, CurveInput::Red, CurveInput::Green, CurveInput::Blue] {
        let input = sample(&s, ch);
        // In this fixture, remove every operation after the desired boundary explicitly.
        // Expanding the profile first preserves its upstream tone/colour and preceding curves.
        let mut previous = crate::profiles::effective(&s, &SourceInfo::default()).into_owned();
        previous.profile.id = "lc.color".into();
        previous.curve = ch.predecessors(&previous.curve);
        let reference = crate::render(&source(), &SourceInfo::default(), &previous, &req);
        assert_eq!(input.image, reference.image, "boundary {ch:?}");
        images.push(input.image);
    }
    assert_ne!(images[0], images[1], "parametric contributes before master");
    assert_ne!(images[1], images[2], "master contributes before RGB");
    assert_eq!(images[2], images[3], "the RGB curves have a common predecessor");
    assert_eq!(images[3], images[4]);
    assert_ne!(sample(&s, CurveInput::Red).histogram.r, sample(&s, CurveInput::Red).histogram.b);
}

#[test]
fn grain_lut_and_proof_warning_colours_are_after_the_sample() {
    let s = DevelopSettings::default();
    let before = sample(&s, CurveInput::Master);
    let mut changed = s.clone();
    changed.grain.amount = 100.0;
    changed.profile.id = "lut:curve-input-regression".into();
    let mut info = SourceInfo::default();
    let lut = crate::lut::Lut3d { size: 2, data: vec![[0.9, 0.1, 0.8]; 8], domain_min: [0.0; 3], domain_max: [1.0; 3], title: None };
    info.profiles.set(&changed.profile.id, crate::imported::Registration { lut: Some(lut), ..Default::default() });
    let after = render(&source(), &info, &changed, &RenderRequest::fit(128, 32), None, CurveInput::Master).unwrap();
    let output = crate::render(&source(), &info, &changed, &RenderRequest::fit(128, 32));
    assert_eq!(before.histogram, after.histogram);
    assert_ne!(output.image, after.image);
    let mut req = RenderRequest::fit(128, 32);
    req.proof = Some(Proof { space: OutputSpace::Srgb, dest_warning: true, display_warning: true, ..Default::default() });
    let warning = render(&source(), &SourceInfo::default(), &s, &req, None, CurveInput::Master).unwrap();
    req.proof.as_mut().unwrap().dest_warning = false;
    req.proof.as_mut().unwrap().display_warning = false;
    assert_eq!(warning.histogram, render(&source(), &SourceInfo::default(), &s, &req, None, CurveInput::Master).unwrap().histogram);
}

#[test]
fn crop_changes_the_sample_but_zoom_windows_do_not_and_sizes_are_bounded() {
    let mut s = DevelopSettings::default();
    let req = RenderRequest::fit(128, 32);
    let whole = render(&source(), &SourceInfo::default(), &s, &req, None, CurveInput::Master).unwrap();
    let window = RenderRequest { window: Some(PixelWindow { x: 32, y: 0, w: 32, h: 32 }), ..req };
    assert_eq!(whole.histogram, render(&source(), &SourceInfo::default(), &s, &window, None, CurveInput::Master).unwrap().histogram);
    s.crop.geometry.rect = lightcraft_geom::Rect::new(0.5, 0.0, 1.0, 1.0);
    let cropped = render(&source(), &SourceInfo::default(), &s, &req, None, CurveInput::Master).unwrap();
    assert_ne!(whole.histogram, cropped.histogram);
    let uncropped = RenderRequest { apply_crop: false, ..req };
    assert_eq!(whole.histogram, render(&source(), &SourceInfo::default(), &s, &uncropped, None, CurveInput::Master).unwrap().histogram);
    let huge = RenderRequest::fit(usize::MAX, usize::MAX);
    let bounded = render(&source(), &SourceInfo::default(), &s, &huge, None, CurveInput::Master).unwrap();
    assert!(bounded.image.width <= EDGE && bounded.image.height <= EDGE);
    assert!(bounded.histogram.total <= (EDGE * EDGE) as u32);
}

#[test]
fn hdr_preview_uses_its_sdr_rendition_and_bins_do_not_alias_headroom_to_white() {
    let mut s = DevelopSettings::default();
    s.hdr.enabled = true;
    s.hdr.sdr_brightness = -50.0;
    let preview = sample(&s, CurveInput::Master);
    assert_eq!(preview.histogram, sample(&s.sdr_rendition(), CurveInput::Master).histogram);
    s.hdr.sdr_brightness = 50.0;
    assert_ne!(preview.histogram, sample(&s, CurveInput::Master).histogram);
    let samples = [[0.0; 3], [0.5; 3], [1.0; 3], [1.01; 3], [f32::NAN; 3], [f32::INFINITY; 3], [-0.1; 3]];
    let h = of_encoded(&samples, [0.25, 0.5, 0.25]);
    assert_eq!(h.r.iter().sum::<u32>(), 3);
    assert_eq!(h.r[0], 1);
    assert_eq!(h.r[128], 1);
    assert_eq!(h.r[255], 1);
    assert_eq!(h.luma, h.r);
    let src = Arc::new(Rgb32f::from_fn(8, 8, |_, _| [4.0; 3]));
    let req = RenderRequest { depth: OutputDepth::F32Hdr, ..RenderRequest::fit(8, 8) };
    let high = render(&src, &SourceInfo::default(), &s, &req, None, CurveInput::Parametric).unwrap();
    assert_eq!(high.histogram.r.iter().sum::<u32>(), 0, "HDR values lie beyond the curve axes");
}

#[test]
fn diagnostic_and_normal_renders_share_spatial_cache_without_changing_pixels() {
    let src = source();
    let mut s = DevelopSettings::default();
    s.curve.master = bent();
    s.curve.lights = 60.0;
    s.grain.amount = 50.0;
    let info = SourceInfo::default();
    let req = RenderRequest::fit(128, 32);
    let cache = StageCache::default();
    let before = crate::render_cached(&src, &info, &s, &req, &cache);
    let a = render(&src, &info, &s, &req, Some(&cache), CurveInput::Red).unwrap();
    let b = render(&src, &info, &s, &req, None, CurveInput::Red).unwrap();
    let after = crate::render_cached(&src, &info, &s, &req, &cache);
    assert_eq!(a.histogram, b.histogram);
    assert_eq!(before.image, after.image);
    assert_eq!(before.histogram, after.histogram);
}

#[test]
fn input_uses_the_display_primaries_and_effective_edit() {
    let src = source();
    let info = SourceInfo::default();
    // up to V17 the curves act on the encoded output, in the display's primaries (V18's read ProPhoto)
    let mut s = DevelopSettings { process: lightcraft_develop::Process::V17.version(), ..DevelopSettings::default() };
    s.light.exposure = 1.0;
    s.curve.lights = 55.0;
    s.curve.master = bent();
    s.set_section_enabled("light", false);
    let req = RenderRequest::fit(128, 32);
    let disabled = render(&src, &info, &s, &req, None, CurveInput::Red).unwrap();
    let mut effective = s.effective().into_owned();
    effective.curve = CurveInput::Red.predecessors(&effective.curve);
    assert_eq!(disabled.image, crate::render(&src, &info, &effective, &req).image);
    let mut previous = DevelopSettings { process: lightcraft_develop::Process::V17.version(), ..DevelopSettings::default() };
    previous.curve.lights = 45.0;
    let srgb = render(&src, &info, &previous, &req, None, CurveInput::Red).unwrap();
    for space in [OutputSpace::DisplayP3, OutputSpace::Rec2020] {
        let display = RenderRequest { display: crate::DisplaySpace::of(space, 7), ..req };
        let input = render(&src, &info, &previous, &display, None, CurveInput::Red).unwrap();
        let normal = crate::render(&src, &info, &previous, &display);
        assert_eq!(input.image, normal.image, "the prefix is encoded in the actual preview primaries");
        assert_ne!(input.histogram, srgb.histogram);
        let proof = RenderRequest { proof: Some(Proof { space: OutputSpace::Srgb, ..Default::default() }), ..display };
        let proof_input = render(&src, &info, &previous, &proof, None, CurveInput::Red).unwrap();
        assert_eq!(proof_input.image, crate::render(&src, &info, &previous, &proof).image);
    }
}

/// A visible brush mask of `strokes`.
fn brush(strokes: Vec<lightcraft_develop::BrushStroke>) -> lightcraft_develop::Mask {
    use lightcraft_develop::{Mask, MaskComponent, MaskShape};
    let component = MaskComponent { name: None, op: Default::default(), invert: false, shape: MaskShape::Brush { strokes } };
    Mask { visible: true, components: vec![component], ..Default::default() }
}

// Review of #987: mask preparation drops the strokes past the budget, so a sample of an over-budget
// brush is not this edit's input. It fails, like the normal preview, at the diagnostic's own size.
#[test]
fn an_over_budget_brush_mask_fails_the_sample_instead_of_dropping_strokes() {
    use lightcraft_develop::BrushStroke;
    let stroke = |x0: f64, x1: f64| BrushStroke { points: vec![Point::new(x0, 0.5), Point::new(x1, 0.5)], size: 0.05, ..Default::default() };
    let full_size = RenderRequest::fit(4096, 4096);
    // ten far-flung strokes, 640,000 dabs each at the sample's 256 px: past the mask's budget of two million
    let mut s = DevelopSettings::default();
    s.masks.push(brush(vec![stroke(-4000.0, 4000.0); 10]));
    let err = render(&source(), &SourceInfo::default(), &s, &full_size, None, CurveInput::Master).err().unwrap_or_default();
    assert!(err.contains("dabs"), "{err}");
    // a brush within its budget still samples
    let mut s = DevelopSettings::default();
    s.masks.push(brush(vec![stroke(0.2, 0.6)]));
    assert!(render(&source(), &SourceInfo::default(), &s, &full_size, None, CurveInput::Master).is_ok());
}

/// Under V18 the curves read the colour where the curve stage runs, after the tone map and before the colour tools:
/// Saturation, which comes after them, leaves every curve's input alone; on V17 it is part of it (review on #4076).
#[test]
fn v18_samples_where_the_curve_stage_reads_not_after_the_colour_tools() {
    use lightcraft_develop::Process;
    for ch in [CurveInput::Parametric, CurveInput::Master, CurveInput::Red] {
        let on = |p: Process, saturation: f64| {
            let mut s = DevelopSettings { process: p.version(), ..DevelopSettings::default() };
            s.color.saturation = saturation;
            sample(&s, ch).histogram
        };
        assert_eq!(on(Process::V18, -100.0), on(Process::V18, 0.0), "V18 {ch:?}: Saturation is after the curves");
        assert_ne!(on(Process::V17, -100.0), on(Process::V17, 0.0), "V17 {ch:?}: the curves read the encoded output");
    }
}

/// Under V18 the colour tools and the vignette, which come after the curve stage, change neither the sample nor its
/// key, so a colour-slider drag does not re-render the curve editor's input; up to V17 they change both (review on
/// #4076).
#[test]
fn v18_key_leaves_out_the_tools_after_the_curve_stage() {
    use lightcraft_develop::Process;
    for ch in [CurveInput::Parametric, CurveInput::Master, CurveInput::Red] {
        for p in [Process::V17, Process::V18] {
            let base = DevelopSettings { process: p.version(), ..DevelopSettings::default() };
            let mut later = base.clone();
            later.color.vibrance = 60.0;
            later.color.saturation = -40.0;
            later.grading.shadows.hue = 220.0;
            later.grading.shadows.sat = 60.0;
            later.vignette.amount = -80.0;
            let same_key = ch.settings_key(&base) == ch.settings_key(&later);
            let same_sample = sample(&base, ch).histogram == sample(&later, ch).histogram;
            if p == Process::V18 {
                assert!(same_key && same_sample, "{ch:?}: key {same_key}, sample {same_sample}");
            } else {
                assert!(!same_key && !same_sample, "{ch:?}: key {same_key}, sample {same_sample}");
            }
        }
    }
}

/// Under V18 the colour mixer runs before the curve stage, and Calibration's primaries too (V18 to V41 as the matrix
/// before the tone map, from V45 in the mixer stage), so each changes both the sample and its key.
#[test]
fn v18_key_keeps_the_mixer_before_the_curve_stage() {
    use lightcraft_develop::Process;
    for process in [Process::V18, Process::V45] {
        let base = DevelopSettings { process: process.version(), ..DevelopSettings::default() };
        let mut mixed = base.clone();
        mixed.mixer.orange.sat = 70.0;
        mixed.mixer.blue.lum = -60.0;
        let mut calibrated = base.clone();
        calibrated.calibration.red_hue = 60.0;
        calibrated.calibration.blue_sat = -80.0;
        for ch in [CurveInput::Parametric, CurveInput::Master, CurveInput::Red] {
            for (name, edited) in [("mixer", &mixed), ("calibration", &calibrated)] {
                let same_key = ch.settings_key(&base) == ch.settings_key(edited);
                let same_sample = sample(&base, ch).histogram == sample(edited, ch).histogram;
                assert!(!same_key && !same_sample, "{process:?} {ch:?} {name}: key {same_key}, sample {same_sample}");
            }
        }
    }
}

/// On Apple ProRAW the chain applies Whites, so the curve stage the sample is built with leaves it out, as the render's
/// does: Whites alone gives no stage, a curve a stage of its own (review on #4076).
#[test]
fn proraw_curve_input_applies_whites_once() {
    use lightcraft_develop::Process;
    let mut s = DevelopSettings { process: Process::V18.version(), ..DevelopSettings::default() };
    s.light.whites = 40.0;
    assert!(crate::finish::curve_stage_for(&s, false).is_some(), "elsewhere the stage applies Whites");
    assert!(crate::finish::curve_stage_for(&s, true).is_none(), "on ProRAW the chain does");
    s.curve.master = bent();
    let with_curve = crate::finish::curve_stage_for(&s, true).expect("the curve");
    let mut alone = s.clone();
    alone.light.whites = 0.0;
    let curve_only = crate::finish::curve_stage_for(&alone, false).expect("the curve");
    assert_eq!(with_curve.base.v, curve_only.base.v, "the ProRAW stage is the curve without Whites");
}

/// On Apple ProRAW under V18, Whites moves the curve editor's input histogram as far as it moves the render, not
/// twice as far: the sample's stage leaves Whites to the ProRAW chain as the render's does (review on #4076).
#[test]
fn proraw_whites_moves_the_input_histogram_once() {
    use lightcraft_develop::Process;
    let info = crate::tests_proraw::proraw_info();
    let src = Arc::new(lightcraft_scenes::demo_library()[0].render(160, 106));
    let req = RenderRequest::fit(160, 106);
    let mean = |h: &crate::Histogram| {
        let n: u64 = h.luma.iter().map(|&c| u64::from(c)).sum();
        h.luma.iter().enumerate().map(|(i, &c)| i as f64 * f64::from(c)).sum::<f64>() / n.max(1) as f64
    };
    let at = |whites: f64| {
        let mut s = DevelopSettings { process: Process::V18.version(), ..DevelopSettings::for_raw(5200.0, 4.0) };
        s.light.whites = whites;
        let input = render(&src, &info, &s, &req, None, CurveInput::Parametric).unwrap().histogram;
        let output = crate::render(&src, &info, &s, &req).histogram;
        (mean(&input), mean(&output))
    };
    let ((i0, o0), (i1, o1)) = (at(0.0), at(60.0));
    let (moved_in, moved_out) = (i1 - i0, o1 - o0);
    assert!(moved_out > 1.0, "Whites brightens the ProRAW render: {o0} -> {o1}");
    assert!(moved_in < 1.15 * moved_out, "the input histogram moves {moved_in} bins for the render's {moved_out}");
}

/// From V41 a raw's Vibrance runs before the tone map, so it changes both the curves' input and its key (#521).
#[test]
fn v41_key_keeps_vibrance_before_the_tone_map() {
    use lightcraft_develop::Process;
    let raw = SourceInfo { raw: true, ..Default::default() };
    let histogram = |s: &DevelopSettings, ch| render(&source(), &raw, s, &RenderRequest::fit(128, 32), None, ch).unwrap().histogram;
    for ch in [CurveInput::Parametric, CurveInput::Master, CurveInput::Red] {
        let base = DevelopSettings { process: Process::V41.version(), ..DevelopSettings::default() };
        let mut vivid = base.clone();
        vivid.color.vibrance = 80.0;
        let same_key = ch.settings_key(&base) == ch.settings_key(&vivid);
        let same_sample = histogram(&base, ch) == histogram(&vivid, ch);
        assert!(!same_key && !same_sample, "{ch:?}: key {same_key}, sample {same_sample}");
    }
}
