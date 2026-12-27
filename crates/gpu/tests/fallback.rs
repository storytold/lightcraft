//! Issue #78: a GPU render that cannot be trusted — over the device's buffer limits, a device
//! error, work that silently did not run — must come back as `None` (the caller renders on the
//! CPU) with the reason recorded, never as an image of zeros. One test, sequential: the simulated
//! fatal faults stop GPU use on this thread until `reset_failures` (issue #675: on this thread
//! only, so a test of the fallback can run beside tests that render on the GPU).
//! Skips (passes with a note) when no GPU adapter exists.

use std::sync::Arc;

use lightcraft_develop::{DevelopSettings, Mask, MaskComponent, MaskOp, MaskShape, Spot, SpotMode};
use lightcraft_geom::Point;
use lightcraft_gpu::{Fallback, Fault};
use lightcraft_pipeline::{DeepSamples, OutputDepth, RenderRequest, SourceInfo, render};
use lightcraft_raster::{Rgb32f, Rgba8};

fn mean_abs_diff(a: &Rgba8, b: &Rgba8) -> f64 {
    let sum: u64 = a.data.iter().zip(&b.data).map(|(p, q)| (0..3).map(|c| p[c].abs_diff(q[c]) as u64).sum::<u64>()).sum();
    sum as f64 / (a.data.len() * 3) as f64
}

fn masked(s: &mut DevelopSettings, k: usize) {
    for i in 0..k {
        let c = Point::new(0.2 + 0.2 * i as f64, 0.5);
        s.masks.push(Mask {
            id: i as u32 + 1,
            components: vec![MaskComponent {
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Radial { center: c, rx: 0.2, ry: 0.15, angle: 0.0, feather: 50.0, invert: false },
            }],
            ..Default::default()
        });
        s.masks[i].adjust.exposure = 0.5;
    }
}

#[test]
fn failed_gpu_renders_fall_back_with_a_reason() {
    if !lightcraft_gpu::available() {
        lightcraft_testkit::skip!(Gpu, "no GPU adapter ({})", lightcraft_gpu::unavailable_reason().unwrap_or_default());
        return;
    }
    assert_eq!(lightcraft_gpu::unavailable_reason(), None);
    let (w, h) = (1200, 800);
    let src = Arc::new(lightcraft_scenes::demo_library()[0].render(w, h));
    let info = SourceInfo { raw: true, ..Default::default() };
    // (V46's Clarity map alone is larger than the limits below)
    let mut s = DevelopSettings { process: lightcraft_develop::Process::V41.version(), ..Default::default() };
    s.light.exposure = 0.3;
    s.effects.clarity = 20.0;
    masked(&mut s, 2);
    s.masks[0].adjust.moire = 40.0;
    let req = RenderRequest::fit(w, h);
    let cpu = render(&src, &info, &s, &req).image;
    let ok = |what: &str| {
        let g = lightcraft_gpu::render(&src, &info, &s, &req, None)
            .unwrap_or_else(|| panic!("{what}: gpu render ({:?})", lightcraft_gpu::last_fallback()));
        let d = mean_abs_diff(&cpu, &g.image);
        assert!(d < 0.5, "{what}: GPU differs from the CPU by {d:.3} LSB");
    };
    ok("healthy");
    // the render that fell back says why itself; the process-wide diagnostic agrees
    let failed = |what: &str| -> String {
        match lightcraft_gpu::try_render(&src, &info, &s, &req, None) {
            Ok(_) => panic!("{what}: the GPU render must fall back"),
            Err(Fallback::NotTried) => panic!("{what}: the render must be tried on the GPU ({:?})", lightcraft_gpu::unavailable_reason()),
            Err(Fallback::Failed(why)) => {
                assert_eq!(lightcraft_gpu::last_fallback().as_deref(), Some(why.as_str()), "{what}");
                why
            }
        }
    };

    // A binding too small for even one row is still a recoverable limit error.
    lightcraft_gpu::inject_fault(Fault::Limit(1024));
    let why = failed("one row over the limit");
    assert!(why.contains("limit"), "{why}");
    assert!(lightcraft_gpu::available(), "a limit is no device failure");

    // The RGB image exceeds the first limit. Only the packed alpha and chroma planes exceed the second.
    for limit in [1 << 20, (w * h * 3 * 4 + 1024) as u64] {
        lightcraft_gpu::inject_fault(Fault::Limit(limit));
        ok("banded output");
    }
    ok("after the limit faults");

    // A view's render (with a stage cache) over the limit is not banded: it falls back to the CPU, which reuses the
    // view's cached stages instead of redoing the whole CPU preparation on every slider frame.
    let cache = lightcraft_pipeline::StageCache::default();
    for limit in [1 << 20, (w * h * 3 * 4 + 1024) as u64] {
        lightcraft_gpu::inject_fault(Fault::Limit(limit));
        match lightcraft_gpu::try_render(&src, &info, &s, &req, Some(&cache)) {
            Err(Fallback::Failed(why)) => assert!(why.contains("limit"), "{why}"),
            other => panic!("a cached view over the limit falls back to the CPU: {:?}", other.map(|_| ())),
        }
        assert!(lightcraft_gpu::available(), "a limit is no device failure");
    }
    ok("after the cached-view limit faults");

    // a device (validation) error: captured by the render's error scope; the GPU is not used again
    // on this thread — other threads keep it (a simulated failure, not a real one)
    lightcraft_gpu::inject_fault(Fault::Validation);
    let why = failed("validation error");
    assert!(why.contains("device error"), "{why}");
    assert!(!lightcraft_gpu::available());
    assert!(lightcraft_gpu::unavailable_reason().is_some_and(|r| r.contains("device error")), "{:?}", lightcraft_gpu::unavailable_reason());
    assert_eq!(lightcraft_gpu::render(&src, &info, &s, &req, None).map(|_| ()), None, "no GPU render on this thread after a fatal fault");
    let elsewhere = std::thread::spawn(|| (lightcraft_gpu::available(), lightcraft_gpu::unavailable_reason())).join();
    assert_eq!(elsewhere.ok(), Some((true, None)), "a simulated failure switches the GPU off for its own thread only");
    lightcraft_gpu::reset_failures();
    assert_eq!(lightcraft_gpu::unavailable_reason(), None);
    ok("after a device error");

    // the per-pixel work never runs (a driver dropping a submission without an error): before
    // the fix this came back as a fully black image
    lightcraft_gpu::inject_fault(Fault::DropWork);
    let why = failed("dropped work");
    assert!(why.contains("incomplete"), "an unwritten image must not be returned: {why}");
    assert!(!lightcraft_gpu::available());
    lightcraft_gpu::reset_failures();
    ok("after dropped work");
    check_deep_failures(&src, &info, &s, &req);
    ok("after dropped deep work");

    check_black_output(&info);

    // Content-aware Fill renders on the GPU at export depth too (its boxes are patched on the CPU).
    s.spots.push(Spot { mode: SpotMode::Fill, points: vec![Point::new(0.5, 0.5)], ..Default::default() });
    let deep = RenderRequest { depth: OutputDepth::U16, ..req };
    assert!(lightcraft_gpu::try_render(&src, &info, &s, &deep, None).is_ok());
}

fn check_deep_failures(src: &Arc<Rgb32f>, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest) {
    // Deep readback must distinguish a cleared word from a written black sample at every depth.
    for depth in [OutputDepth::F32Hdr, OutputDepth::U16, OutputDepth::F32Linear] {
        let deep = RenderRequest { depth, ..*req };
        lightcraft_gpu::inject_fault(Fault::Limit(1024));
        let limited = lightcraft_gpu::try_render(src, info, s, &deep, None).err();
        assert!(matches!(limited, Some(Fallback::Failed(ref why)) if why.contains("limit")), "{depth:?}: {limited:?}");
        assert!(lightcraft_gpu::available(), "{depth:?}: a limit is recoverable");

        lightcraft_gpu::inject_fault(Fault::DropWork);
        let dropped = lightcraft_gpu::try_render(src, info, s, &deep, None).err();
        assert!(matches!(dropped, Some(Fallback::Failed(ref why)) if why.contains("incomplete")), "{depth:?}: {dropped:?}");
        assert!(!lightcraft_gpu::available(), "{depth:?}: incomplete work disables GPU rendering on this thread");
        lightcraft_gpu::reset_failures();
    }
}

fn check_black_output(info: &SourceInfo) {
    // U8 still falls back for an entirely black preview. Deep SDR readback can validate written zeros.
    let black = Arc::new(Rgb32f::filled(256, 256, [0.0; 3]));
    let settings = DevelopSettings::default();
    let black_req = RenderRequest::fit(256, 256);
    match lightcraft_gpu::try_render(&black, info, &settings, &black_req, None) {
        Err(Fallback::Failed(why)) => assert!(why.contains("black"), "{why}"),
        other => panic!("a black result is redone on the CPU: {:?}", other.map(|_| ())),
    }
    assert!(lightcraft_gpu::last_fallback().unwrap_or_default().contains("black"));
    assert!(lightcraft_gpu::available());
    for depth in [OutputDepth::U16, OutputDepth::F32Linear] {
        let req = RenderRequest { depth, ..black_req };
        let gpu = lightcraft_gpu::try_render(&black, info, &settings, &req, None).expect("written black export");
        let deep = gpu.deep.expect("black export samples");
        match (depth, deep.samples) {
            (OutputDepth::U16, DeepSamples::U16(v)) => assert!(v.len() == 256 * 256 * 3 && v.iter().all(|&v| v == 0)),
            (OutputDepth::F32Linear, DeepSamples::F32(v)) => assert!(v.len() == 256 * 256 * 3 && v.iter().all(|&v| v == 0.0)),
            _ => panic!("{depth:?}: wrong sample format"),
        }
    }
}

#[test]
fn unfinished_crop_cannot_become_an_opaque_band() {
    if !lightcraft_gpu::available() {
        lightcraft_testkit::skip!(Gpu, "no GPU adapter");
        return;
    }
    // A decoded JPEG or embedded preview. The finish shader writes opaque pixels even
    // where a geometry dispatch left a cleared buffer untouched (#3037).
    let src = Arc::new(lightcraft_raster::Rgb32f::filled(601, 401, [0.3; 3]));
    let info = SourceInfo::default();
    let mut s = DevelopSettings::default();
    s.crop.geometry.angle = 3.0;
    s.crop.geometry.rect = lightcraft_geom::Rect::new(0.05, 0.05, 0.95, 0.95);
    let req = RenderRequest::fit(601, 401);
    let stages = lightcraft_pipeline::StageCache::default();
    lightcraft_gpu::inject_fault(Fault::PartialCrop);
    let result = lightcraft_gpu::try_render(&src, &info, &s, &req, Some(&stages));
    lightcraft_gpu::reset_failures();
    match result {
        Err(Fallback::Failed(why)) => assert!(why.contains("incomplete"), "{why}"),
        Err(Fallback::NotTried) => panic!("expected GPU rendering"),
        Ok(r) => {
            let rows = r.image.data.rchunks_exact(r.image.width).take_while(|row| row.iter().all(|p| *p == [0, 0, 0, 255])).count();
            panic!("accepted {rows} opaque black rows in a {}×{} crop", r.image.width, r.image.height);
        }
    }
    assert_eq!(lightcraft_gpu::stage_bytes(&stages), 0, "a later edit could reuse the failed crop");
    for depth in [OutputDepth::F32Hdr, OutputDepth::U16, OutputDepth::F32Linear] {
        let deep = RenderRequest { depth, ..req };
        lightcraft_gpu::inject_fault(Fault::PartialCrop);
        let result = lightcraft_gpu::try_render(&src, &info, &s, &deep, Some(&stages)).err();
        lightcraft_gpu::reset_failures();
        assert!(matches!(result, Some(Fallback::Failed(ref why)) if why.contains("incomplete")), "{depth:?}: {result:?}");
        assert_eq!(lightcraft_gpu::stage_bytes(&stages), 0, "{depth:?}: a later edit could reuse the failed crop");
    }
    let retry = lightcraft_gpu::try_render(&src, &info, &s, &req, Some(&stages)).expect("healthy render");
    assert!(retry.image.data.iter().all(|p| p[0] > 0 && p[3] == 255));
}

#[test]
fn a_short_rgb_source_cannot_turn_into_a_complete_crop() {
    if !lightcraft_gpu::available() {
        lightcraft_testkit::skip!(Gpu, "no GPU adapter");
        return;
    }
    let mut s = DevelopSettings::default();
    s.crop.geometry.rect = lightcraft_geom::Rect::new(0.1, 0.05, 0.9, 0.95);
    let stages = lightcraft_pipeline::StageCache::default();
    for (width, height) in [(601, 401), (usize::MAX, 2), (0, 1)] {
        let src = Arc::new(lightcraft_raster::Rgb32f { width, height, data: vec![[0.3; 3]; 601 * 260] });
        let r = lightcraft_gpu::try_render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(601, 401), Some(&stages));
        if let Ok(r) = r {
            let black = r.image.data.rchunks_exact(r.image.width).take_while(|row| row.iter().all(|p| *p == [0, 0, 0, 255])).count();
            panic!("accepted malformed {width}×{height} source with {black} opaque black rows");
        }
        assert_eq!(lightcraft_gpu::stage_bytes(&stages), 0);
        assert!(lightcraft_gpu::available());
    }
}

#[test]
fn a_grid_over_the_device_limit_only_declines_that_render() {
    if !lightcraft_gpu::available() {
        lightcraft_testkit::skip!(Gpu, "no GPU adapter");
        return;
    }
    // A single row fits in 12 MiB but takes 65,536 groups in X. Devices
    // allowing that many can render it. Others must remain usable.
    let w = 1 << 20;
    let src = Arc::new(lightcraft_raster::Rgb32f::filled(w, 1, [0.3; 3]));
    lightcraft_gpu::inject_fault(Fault::Limit(128 << 20));
    let result = lightcraft_gpu::try_render(&src, &SourceInfo::default(), &DevelopSettings::default(), &RenderRequest::fit(w, 1), None);
    assert!(lightcraft_gpu::available(), "{:?}", lightcraft_gpu::unavailable_reason());
    match result {
        Err(Fallback::Failed(reason)) => assert!(reason.contains("limit"), "{reason}"),
        Err(Fallback::NotTried) => panic!("expected GPU rendering"),
        Ok(r) => assert!(r.image.data.iter().all(|p| p[0] > 0)),
    }
}

/// A mask's own Point Color renders on the GPU: `draws` says so, the section eye / a sample that shifts nothing / a
/// hidden mask change nothing about that, and a render whose masks carry more samples than the kernel's table holds is
/// the one the GPU gives up before any device work (the CPU renders it).
#[test]
fn a_mask_point_color_is_rendered_on_the_gpu() {
    use lightcraft_develop::PointColor;
    let sample = PointColor { lum: 0.6, chroma: 0.1, hue: 60.0, hue_shift: 80.0, range: 100.0, ..Default::default() };
    let mut s = DevelopSettings::default();
    masked(&mut s, 1);
    assert!(lightcraft_gpu::draws(&s, 17));
    s.masks[0].point_colors.push(PointColor::default());
    assert!(lightcraft_gpu::draws(&s, 17));
    s.masks[0].point_colors[0] = sample;
    assert!(lightcraft_gpu::draws(&s, 17));
    // the table holds 128 samples: 16 masks of 8 fill it, a 17th sample does not fit
    let mut full = DevelopSettings::default();
    masked(&mut full, 17);
    for m in full.masks.iter_mut().take(16) {
        m.point_colors = vec![sample; lightcraft_develop::MAX_POINT_COLORS];
    }
    assert!(lightcraft_gpu::draws(&full, 17));
    full.masks[16].point_colors = vec![sample];
    assert!(!lightcraft_gpu::draws(&full, 17));
    // ... unless the photo is so large that its renders apply only the first 16 masks
    assert!(lightcraft_gpu::draws(&full, 16));
    // ... unless the extra ones don't count: a hidden mask, the section eye, a sample that shifts nothing, a B&W photo
    let mut other = full.clone();
    other.masks[16].visible = false;
    assert!(lightcraft_gpu::draws(&other, 17));
    other = full.clone();
    other.masks[16].set_section_enabled("pointColor", false);
    assert!(lightcraft_gpu::draws(&other, 17));
    other = full.clone();
    other.masks[16].point_colors = vec![PointColor::default()];
    assert!(lightcraft_gpu::draws(&other, 17));
    other = full.clone();
    other.treatment = lightcraft_develop::Treatment::Bw;
    assert!(lightcraft_gpu::draws(&other, 17));
    if !lightcraft_gpu::available() {
        lightcraft_testkit::skip!(Gpu, "no GPU adapter ({})", lightcraft_gpu::unavailable_reason().unwrap_or_default());
        return;
    }
    // the render beyond the table is refused from its plan, never tried on the device; within it, it is drawn
    let src = Arc::new(lightcraft_scenes::demo_library()[0].render(320, 200));
    let info = SourceInfo { raw: true, ..Default::default() };
    let req = RenderRequest::fit(320, 200);
    assert_eq!(lightcraft_gpu::try_render(&src, &info, &full, &req, None).err(), Some(Fallback::NotTried));
    assert!(lightcraft_gpu::try_render(&src, &info, &s, &req, None).is_ok(), "{:?}", lightcraft_gpu::last_fallback());
    // a small copy of a 40 MP photo applies at most 16 masks, so the samples of the ones past them reach no table
    let large = SourceInfo { native_size: Some((8000, 5000)), ..info };
    assert!(lightcraft_gpu::try_render(&src, &large, &full, &req, None).is_ok(), "{:?}", lightcraft_gpu::last_fallback());
}
