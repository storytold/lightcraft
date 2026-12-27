//! HDR editing: the HDR render ([`OutputDepth::F32Hdr`]) and the SDR rendition every other render uses.

use lightcraft_develop::DevelopSettings;
use lightcraft_raster::Rgb32f;

use crate::{DeepSamples, OutputDepth, RenderRequest, SourceInfo, render};

fn sunset() -> Rgb32f {
    let lib = lightcraft_scenes::demo_library();
    let s = lib.iter().find(|s| s.kind == lightcraft_scenes::Kind::OceanSunset).map(|s| s.render(240, 160));
    s.unwrap_or_else(|| lib[0].render(240, 160))
}

fn raw() -> SourceInfo {
    SourceInfo { raw: true, ..Default::default() }
}

fn hdr_on(max_ev: f64) -> DevelopSettings {
    let mut s = DevelopSettings::default();
    s.hdr.enabled = true;
    s.hdr.max_ev = max_ev;
    s
}

fn deep(src: &Rgb32f, s: &DevelopSettings, depth: OutputDepth) -> Vec<f32> {
    deep_sized(src, s, depth).1
}

/// [`deep`] with the rendered width.
fn deep_sized(src: &Rgb32f, s: &DevelopSettings, depth: OutputDepth) -> (usize, Vec<f32>) {
    let req = RenderRequest { depth, ..RenderRequest::fit(240, 240) };
    match render(src, &raw(), s, &req).deep.map(|d| (d.width, d.samples)) {
        Some((width, DeepSamples::F32(v))) => (width, v),
        other => panic!("expected float samples, got {other:?}"),
    }
}

#[test]
fn hdr_render_keeps_highlights_up_to_the_peak() {
    let src = sunset();
    let v = deep(&src, &hdr_on(3.0), OutputDepth::F32Hdr);
    assert!(v.iter().all(|x| x.is_finite() && (0.0..=8.0 + 1e-4).contains(x)));
    let max = v.iter().copied().fold(0.0f32, f32::max);
    assert!(max > 1.5, "the sun should rise above SDR white, max {max}");
    // a smaller headroom limit caps lower
    let v1 = deep(&src, &hdr_on(1.0), OutputDepth::F32Hdr);
    assert!(v1.iter().all(|x| *x <= 2.0 + 1e-4));
}

#[test]
fn hdr_midtones_match_the_sdr_render() {
    let src = sunset();
    let hdr = deep(&src, &hdr_on(3.0), OutputDepth::F32Hdr);
    let sdr = deep(&src, &DevelopSettings::default(), OutputDepth::F32Linear);
    // pixels whose brightest channel is a midtone (bright saturated colours legitimately differ:
    // SDR desaturates them at white, HDR keeps their colour)
    let mut n = 0;
    for (h, s) in hdr.as_chunks::<3>().0.iter().zip(sdr.as_chunks::<3>().0) {
        if s.iter().all(|v| *v < 0.15) {
            for (a, b) in h.iter().zip(s) {
                assert!((a - b).abs() < 2e-3, "{h:?} vs {s:?}");
            }
            n += 1;
        }
    }
    assert!(n > 100, "the scene should have midtones and shadows ({n})");
}

#[test]
fn hdr_keeps_the_camera_tone_curve_in_the_midtones() {
    // A raw with a fitted camera look (brighter midtones than the generic curve): its HDR render
    // used to drop the look and come out more than a stop darker than the SDR render.
    let knots = std::array::from_fn(|i| {
        let x = 0.004 * 1.18f32.powi(i as i32);
        [x, 1.0 - (-2.0 * x).exp()]
    });
    let info = SourceInfo { camera_tone: crate::tone::CameraTone::new(knots), ..raw() };
    let src = sunset();
    let render_at = |s: &DevelopSettings, depth| {
        let req = RenderRequest { depth, ..RenderRequest::fit(240, 240) };
        match render(&src, &info, s, &req).deep.map(|d| d.samples) {
            Some(DeepSamples::F32(v)) => v,
            other => panic!("expected float samples, got {other:?}"),
        }
    };
    let hdr = render_at(&hdr_on(3.0), OutputDepth::F32Hdr);
    let sdr = render_at(&DevelopSettings::default(), OutputDepth::F32Linear);
    let mut n = 0;
    for (h, s) in hdr.as_chunks::<3>().0.iter().zip(sdr.as_chunks::<3>().0) {
        if s.iter().all(|v| *v < 0.4) {
            for (a, b) in h.iter().zip(s) {
                assert!((a - b).abs() < 2e-3, "{h:?} vs {s:?}");
            }
            n += 1;
        }
    }
    assert!(n > 100, "the scene should have midtones and shadows ({n})");
    assert!(hdr.iter().any(|v| *v > 1.0), "highlights go past SDR white");
}

#[test]
fn f32hdr_without_hdr_is_the_sdr_float_render() {
    let src = sunset();
    let s = DevelopSettings::default();
    assert_eq!(deep(&src, &s, OutputDepth::F32Hdr), deep(&src, &s, OutputDepth::F32Linear));
}

#[test]
fn sdr_renders_of_an_hdr_edit_use_the_sdr_rendition() {
    let src = sunset();
    let req = RenderRequest::fit(240, 240);
    // neutral offsets: identical to the edit with HDR off
    let plain = render(&src, &raw(), &DevelopSettings::default(), &req);
    let on = render(&src, &raw(), &hdr_on(3.0), &req);
    assert_eq!(plain.image.data, on.image.data);
    // offsets apply to every SDR render
    let mut s = hdr_on(3.0);
    s.hdr.sdr_brightness = 50.0;
    s.hdr.sdr_highlights = -40.0;
    let brighter = render(&src, &raw(), &s, &req);
    let expect = render(&src, &raw(), &s.sdr_rendition(), &req);
    assert_eq!(brighter.image.data, expect.image.data);
    assert_ne!(brighter.image.data, plain.image.data);
    let r = s.sdr_rendition();
    assert!(!r.hdr.enabled && (r.light.exposure - 0.5).abs() < 1e-9 && r.light.highlights == -40.0);
}

#[test]
fn visualize_hdr_paints_only_what_rises_above_white() {
    use crate::Overlay;
    use crate::visualize::HDR_BANDS;
    let src = sunset();
    let req = RenderRequest { overlay: Overlay::HdrRange, ..RenderRequest::fit(240, 240) };
    let banded = |p: &[u8; 4]| HDR_BANDS.iter().any(|b| (0..3).all(|k| (p[k] as i32 - b[k] as i32).abs() < 70) && p[0] > p[2] + 40);
    let on = render(&src, &raw(), &hdr_on(3.0), &req);
    let n = on.image.data.iter().filter(|p| banded(p)).count();
    assert!(n > 0 && n < on.image.data.len() / 3, "{n} banded pixels");
    // the rest is grey
    assert!(on.image.data.iter().filter(|p| !banded(p)).all(|p| p[0] == p[1] && p[1] == p[2]));
    // HDR off: the overlay draws nothing
    let off = render(&src, &raw(), &DevelopSettings::default(), &req);
    let plain = render(&src, &raw(), &DevelopSettings::default(), &RenderRequest::fit(240, 240));
    assert_eq!(off.image.data, plain.image.data);
}

#[test]
fn hdr_histogram_shows_the_range_above_sdr_white_on_a_fixed_scale() {
    let src = sunset();
    let req = RenderRequest::fit(240, 240);
    // SDR edits, and requests the image's own histogram describes, have none
    assert!(crate::hdr_histogram(&src, &raw(), &DevelopSettings::default(), &req).is_none());
    let mut s = hdr_on(3.0);
    s.light.exposure = 1.0;
    for other in [
        RenderRequest { depth: OutputDepth::U16, ..req },
        RenderRequest { window: Some(crate::PixelWindow { x: 0, y: 0, w: 8, h: 8 }), ..req },
        RenderRequest { proof: Some(crate::Proof::default()), ..req },
        RenderRequest { quality: crate::Quality::Draft, ..req },
    ] {
        assert!(crate::hdr_histogram(&src, &raw(), &s, &other).is_none());
    }
    let h = crate::hdr_histogram(&src, &raw(), &s, &req).expect("an HDR edit's histogram");
    let samples = deep(&src, &s, OutputDepth::F32Hdr);
    let legacy = lightcraft_raster::Histogram::of_hdr(samples.as_chunks::<3>().0, lightcraft_develop::Hdr::MAX_EV_LIMIT as f32);
    assert_eq!(h, legacy);
    let bins = h.hdr.expect("HDR bins");
    assert_eq!(bins.stops, lightcraft_develop::Hdr::MAX_EV_LIMIT as f32, "the whole HDR range");
    assert!(h.above_sdr() > 0.0, "highlights above SDR white: {}", h.above_sdr());
    assert!(h.total > 0);
    // the scale doesn't follow the headroom limit (a damaged one included); the content does
    let highest = |h: &lightcraft_raster::Histogram| h.luma.iter().rposition(|&n| n > 0).unwrap_or(0);
    let top3 = highest(&h);
    s.hdr.max_ev = 1.5;
    let h15 = crate::hdr_histogram(&src, &raw(), &s, &req).unwrap();
    assert_eq!(h15.hdr.unwrap().stops, bins.stops);
    assert!(highest(&h15) < top3, "a lower limit pulls the highlights down: {} vs {top3}", highest(&h15));
    s.hdr.max_ev = f64::NAN;
    assert_eq!(crate::hdr_histogram(&src, &raw(), &s, &req).unwrap().hdr.unwrap().stops, bins.stops);
    // the SDR rendition's own histogram has nothing above white
    assert!(render(&src, &raw(), &hdr_on(3.0), &req).histogram.hdr.is_none());
}

#[test]
fn hdr_histogram_during_mixer_preview_omits_the_previewed_edit() {
    let src = sunset();
    let info = raw();
    let req = RenderRequest::fit(240, 240);
    let histogram = |s: &DevelopSettings, req: &RenderRequest| crate::hdr_histogram(&src, &info, s, req).expect("an HDR histogram");
    let mut s = hdr_on(3.0);
    let original = histogram(&s, &req);

    s.mixer.orange.sat = -100.0;
    assert_ne!(histogram(&s, &req), original, "the orange saturation edit changes the histogram");

    let preview = RenderRequest { overlay: crate::Overlay::MixerBand { band: 1, sat: true }, ..req };
    assert_eq!(histogram(&s, &preview), original, "the mixer preview uses the histogram before the orange edit");
}

/// A profile made for SDR only (`crs:SupportsHighDynamicRange="False"`) shapes the range up to SDR white: in an HDR
/// render its look's darkening vignette (a Paint Overlay at -100) darkens that part and leaves the excess above it,
/// where an ordinary profile's look darkens the whole value as before.
#[test]
fn an_sdr_only_looks_vignette_keeps_the_hdr_headroom() {
    let (w, h) = (96, 64);
    let mut src = Rgb32f::new(w, h);
    src.data.fill([6.0, 6.0, 6.0]);
    let mut look = DevelopSettings::default();
    look.vignette.amount = -100.0;
    look.vignette.style = lightcraft_develop::VignetteStyle::PaintOverlay;
    let corner_and_centre = |sdr_only: bool| {
        let mut info = raw();
        let reg = crate::imported::Registration { look: Some(crate::profiles::Look::new(&look, true)), sdr_only, ..Default::default() };
        info.profiles.set("test:sdr-only-vignette", reg);
        let mut s = hdr_on(3.0);
        // (V23: before Paint settles on a level of its own, so a corner at -100 goes to black)
        s.process = lightcraft_develop::Process::V23.version();
        s.profile.id = "test:sdr-only-vignette".into();
        s.profile.amount = 100.0;
        let req = RenderRequest { depth: OutputDepth::F32Hdr, ..RenderRequest::fit(w, h) };
        let out = render(&src, &info, &s, &req);
        let (ow, oh) = (out.image.width, out.image.height);
        let Some(DeepSamples::F32(v)) = out.deep.map(|d| d.samples) else { panic!("float samples") };
        let at = |x: usize, y: usize| v[(y * ow + x) * 3];
        (at(0, 0), at(ow / 2, oh / 2))
    };
    let (corner, centre) = corner_and_centre(true);
    assert!(centre > 1.5, "the centre is above SDR white: {centre}");
    assert!(corner < centre, "the vignette darkens: {corner} vs {centre}");
    assert!(corner >= centre - 1.0 - 1e-3, "the excess above SDR white stays: corner {corner}, centre {centre}");
    let (plain_corner, plain_centre) = corner_and_centre(false);
    assert!((plain_centre - centre).abs() < 1e-4, "{plain_centre} vs {centre}");
    assert!(plain_corner < 0.05, "an ordinary look darkens the whole value: {plain_corner}");
}

/// A profile made for SDR only at an Amount that applies none of it (0 % of a look with an Amount) is not in the
/// render: the photo's own darkening vignette darkens the whole HDR value, as with no profile. Before, the profile's
/// being made for SDR only still kept the headroom from the photo's own vignette.
#[test]
fn an_sdr_only_profile_at_no_amount_leaves_the_photos_vignette_alone() {
    let (w, h) = (96, 64);
    let mut src = Rgb32f::new(w, h);
    src.data.fill([6.0, 6.0, 6.0]);
    let mut look = DevelopSettings::default();
    look.light.contrast = 30.0;
    let corner = |profile: Option<(f64, bool)>| {
        let mut info = raw();
        let mut s = hdr_on(3.0);
        s.vignette.amount = -100.0;
        s.vignette.style = lightcraft_develop::VignetteStyle::PaintOverlay;
        s.process = lightcraft_develop::Process::V23.version();
        if let Some((amount, supports_amount)) = profile {
            let reg = crate::imported::Registration {
                look: Some(crate::profiles::Look::new(&look, supports_amount)),
                sdr_only: true,
                ..Default::default()
            };
            info.profiles.set("test:sdr-only-at-zero", reg);
            s.profile.id = "test:sdr-only-at-zero".into();
            s.profile.amount = amount;
        }
        let req = RenderRequest { depth: OutputDepth::F32Hdr, ..RenderRequest::fit(w, h) };
        let out = render(&src, &info, &s, &req);
        let Some(DeepSamples::F32(v)) = out.deep.map(|d| d.samples) else { panic!("float samples") };
        v[0]
    };
    let plain = corner(None);
    assert!(plain < 0.05, "the photo's own vignette darkens the whole value: {plain}");
    let at_zero = corner(Some((0.0, true)));
    assert!((at_zero - plain).abs() < 1e-4, "at 0 % the profile changes nothing: {at_zero} vs {plain}");
    // a profile without an Amount applies at any: the headroom stays
    assert!(corner(Some((0.0, false))) > 0.4, "a profile without an Amount is in the render: the headroom stays");
}

/// A profile made for SDR only whose look is only a master point curve, on a photo with a master curve of its own (which
/// stays: two point curves don't add up), applies nothing: the photo's own darkening vignette darkens the whole HDR
/// value at 100 % as at 0 %. With no curve of its own the look's curve applies, and the headroom stays. Before, the
/// Amount alone decided, and the photo's vignette darkened the highlights less at 100 % although nothing of the look was
/// in the render.
#[test]
fn an_sdr_only_look_the_photos_own_curve_blocks_leaves_the_photos_vignette_alone() {
    let (w, h) = (96, 64);
    let mut src = Rgb32f::new(w, h);
    src.data.fill([6.0, 6.0, 6.0]);
    let mut look = DevelopSettings::default();
    look.curve.master = vec![lightcraft_geom::Point::new(0.0, 0.1), lightcraft_geom::Point::new(1.0, 1.0)];
    let corner = |amount: f64, own_curve: bool| {
        let mut info = raw();
        let reg = crate::imported::Registration { look: Some(crate::profiles::Look::new(&look, true)), sdr_only: true, ..Default::default() };
        info.profiles.set("test:sdr-only-curve", reg);
        let mut s = hdr_on(3.0);
        s.vignette.amount = -100.0;
        s.vignette.style = lightcraft_develop::VignetteStyle::PaintOverlay;
        s.process = lightcraft_develop::Process::V23.version();
        if own_curve {
            s.curve.master = vec![lightcraft_geom::Point::new(0.0, 0.0), lightcraft_geom::Point::new(1.0, 0.9)];
        }
        s.profile.id = "test:sdr-only-curve".into();
        s.profile.amount = amount;
        let req = RenderRequest { depth: OutputDepth::F32Hdr, ..RenderRequest::fit(w, h) };
        let out = render(&src, &info, &s, &req);
        let Some(DeepSamples::F32(v)) = out.deep.map(|d| d.samples) else { panic!("float samples") };
        v[0]
    };
    let (at_zero, at_full) = (corner(0.0, true), corner(100.0, true));
    assert!((at_full - at_zero).abs() < 1e-4, "the look applies nothing: {at_full} vs {at_zero}");
    assert!(corner(100.0, false) > 0.4, "the look's curve applies: the headroom stays");
}

/// A profile made for SDR only whose look is only a master point curve, on a photo whose own master curve is that very
/// curve (as the look gives it at 100 %): the photo's curve stays and the look applies nothing, so the photo's own
/// darkening vignette darkens the whole HDR value at 100 % as at 0 %. Before, the resolved curve equalling the look's
/// counted as the look having applied, and at 100 % the vignette kept the headroom. A look curve that does apply (the
/// photo has no curve of its own) still keeps it.
#[test]
fn an_sdr_only_look_whose_curve_the_photo_already_has_leaves_the_photos_vignette_alone() {
    let (w, h) = (96, 64);
    let mut src = Rgb32f::new(w, h);
    src.data.fill([6.0, 6.0, 6.0]);
    let curve = vec![lightcraft_geom::Point::new(0.0, 0.1), lightcraft_geom::Point::new(1.0, 1.0)];
    let mut look = DevelopSettings::default();
    look.curve.master = curve.clone();
    let render_at = |amount: f64, own_curve: bool| {
        let mut info = raw();
        let reg = crate::imported::Registration { look: Some(crate::profiles::Look::new(&look, true)), sdr_only: true, ..Default::default() };
        info.profiles.set("test:sdr-only-same-curve", reg);
        let mut s = hdr_on(3.0);
        s.vignette.amount = -100.0;
        s.vignette.style = lightcraft_develop::VignetteStyle::PaintOverlay;
        s.process = lightcraft_develop::Process::V23.version();
        if own_curve {
            s.curve.master = curve.clone();
        }
        s.profile.id = "test:sdr-only-same-curve".into();
        s.profile.amount = amount;
        let applied = info.profiles.get(&s.profile.id).unwrap().applied_to(crate::profiles::resolve(&s, &info).1, amount);
        let req = RenderRequest { depth: OutputDepth::F32Hdr, ..RenderRequest::fit(w, h) };
        let out = render(&src, &info, &s, &req);
        let Some(DeepSamples::F32(v)) = out.deep.map(|d| d.samples) else { panic!("float samples") };
        (v[0], applied)
    };
    let ((at_zero, applied_at_zero), (at_full, applied_at_full)) = (render_at(0.0, true), render_at(100.0, true));
    assert!(!applied_at_zero && !applied_at_full, "the photo's own curve stays: the look applied nothing");
    assert!(at_zero < 0.05, "the photo's own vignette darkens the whole value: {at_zero}");
    assert!((at_full - at_zero).abs() < 1e-4, "the vignette is the same at 100 % as at 0 %: {at_full} vs {at_zero}");
    let (applying, applied) = render_at(100.0, false);
    assert!(applied, "a look curve that applies counts");
    assert!(applying > 0.4, "the look's curve applies: the headroom stays ({applying})");
}

#[test]
fn whites_moves_hdr_highlights_on_v47() {
    let src = Rgb32f::from_fn(32, 16, |_, _| [2.0; 3]);
    let req = RenderRequest { depth: OutputDepth::F32Hdr, ..RenderRequest::fit(32, 16) };
    let camera = SourceInfo { camera_tone: crate::tone::default_raw_camera_tone(), ..raw() };
    assert!(camera.camera_tone.is_some());
    for info in [raw(), camera, SourceInfo::default()] {
        let sample = |process: lightcraft_develop::Process, whites| {
            let mut s = hdr_on(2.0);
            s.process = process.version();
            s.light.whites = whites;
            match render(&src, &info, &s, &req).deep.unwrap().samples {
                DeepSamples::F32(v) => v[0],
                _ => panic!("expected float samples"),
            }
        };
        use lightcraft_develop::Process;
        let mid = sample(Process::V47, 0.0);
        let low = sample(Process::V47, -100.0);
        let high = sample(Process::V47, 100.0);
        assert!((1.0..4.0).contains(&mid));
        assert!(low < mid - 0.05 && high > mid + 0.05 && high <= 4.0, "{low} {mid} {high}");
        // V41, the process V47 builds on, and every earlier one leave the headroom to the tone map, also the
        // shipped V30, V31, V37 and V41 with Whites set
        for old in [Process::V18, Process::V26, Process::V28, Process::V30, Process::V31, Process::V37, Process::V41] {
            assert_eq!(mid, sample(old, 0.0), "{old:?}");
            assert!((sample(old, 100.0) - mid).abs() < 0.001, "{old:?}");
        }
    }
}

#[test]
fn v41_and_the_numbers_after_it_keep_hdr_whites_out_of_the_headroom_with_vibrance() {
    // V41's Vibrance acts on the scene's light before the tone curve; V47 then shapes the headroom by Whites. A raw
    // colour whose every channel tones above SDR white, with Vibrance on: V41 (and 42 to 46, which name no process
    // and render as V41) leave its headroom to the tone map whatever Whites is, as they did before V47 existed;
    // V47 moves it.
    use lightcraft_develop::{Process, ProcessVersion};
    let src = Rgb32f::from_fn(32, 16, |_, _| [2.4, 2.0, 1.8]);
    let req = RenderRequest { depth: OutputDepth::F32Hdr, ..RenderRequest::fit(32, 16) };
    let sample = |process: ProcessVersion, vibrance: f64, whites: f64| {
        let mut s = hdr_on(2.0);
        s.process = process;
        s.color.vibrance = vibrance;
        s.light.whites = whites;
        match render(&src, &raw(), &s, &req).deep.unwrap().samples {
            DeepSamples::F32(v) => [v[0], v[1], v[2]],
            _ => panic!("expected float samples"),
        }
    };
    let v41 = Process::V41.version();
    let base = sample(v41, 60.0, 0.0);
    assert!(base.iter().all(|v| (1.0..4.0).contains(v)), "{base:?}");
    // the Vibrance stage acts here: without it V41 renders as V37
    assert_ne!(base, sample(Process::V37.version(), 60.0, 0.0));
    for n in [41, 42, 46] {
        assert_eq!(sample(ProcessVersion(n), 60.0, 0.0), base, "{n}");
        for whites in [-100.0, 60.0, 100.0] {
            let c = sample(ProcessVersion(n), 60.0, whites);
            assert!(c.iter().zip(base).all(|(a, b)| (a - b).abs() < 0.001), "{n} {whites}: {c:?} against {base:?}");
        }
    }
    let latest = Process::V47.version();
    assert_eq!(sample(latest, 60.0, 0.0), base, "V47 without Whites renders as V41");
    let (low, high) = (sample(latest, 60.0, -100.0), sample(latest, 60.0, 100.0));
    for i in 0..3 {
        assert!(low[i] < base[i] - 0.05 && high[i] > base[i] + 0.05 && high[i] <= 4.0, "{i}: {low:?} {base:?} {high:?}");
    }
}

#[test]
fn hdr_whites_preserves_tone_order_and_unaffected_renders() {
    use lightcraft_develop::Process;
    let ramp = Rgb32f::from_fn(192, 8, |x, _| [2.0f32.powf(x as f32 / 16.0 - 5.0); 3]);
    for whites in [-100.0, 0.0, 100.0] {
        let mut s = hdr_on(2.0);
        s.process = Process::V47.version();
        s.light.whites = whites;
        let old = DevelopSettings { process: Process::V41.version(), ..s.clone() };
        for src in [&ramp, &sunset()] {
            assert_eq!(deep(src, &s, OutputDepth::F32Linear), deep(src, &old, OutputDepth::F32Linear));
            if whites == 0.0 {
                assert_eq!(deep(src, &s, OutputDepth::F32Hdr), deep(src, &old, OutputDepth::F32Hdr));
            }
        }
        // (the whole first row of the render, which is wider than the ramp: its brightest columns are the last)
        let (width, row) = deep_sized(&ramp, &s, OutputDepth::F32Hdr);
        let prior = deep(&ramp, &old, OutputDepth::F32Hdr);
        assert!(width > 1 && row.len() >= width * 3, "{width} {}", row.len());
        for x in 1..width {
            let i = x * 3;
            assert!(row[i] + 1e-5 >= row[i - 3] && row[i] <= 4.0, "{whites} at {x}");
            if x < 64 {
                assert_eq!(row[i], prior[i], "dark tones at {x}");
            }
        }
    }
}

#[test]
fn hdr_whites_stays_in_the_proraw_chain() {
    use lightcraft_develop::Process;
    let src = sunset();
    let info = crate::tests_proraw::proraw_info();
    let req = RenderRequest { depth: OutputDepth::F32Hdr, ..RenderRequest::fit(240, 240) };
    let samples = |process: Process| {
        let mut s = hdr_on(2.0);
        s.process = process.version();
        s.light.whites = 60.0;
        match render(&src, &info, &s, &req).deep.unwrap().samples {
            DeepSamples::F32(v) => v,
            _ => panic!("expected float samples"),
        }
    };
    let old = samples(Process::V41);
    assert!(old.iter().any(|v| *v > 1.0));
    assert_eq!(old, samples(Process::V47));
}

#[test]
fn hdr_whites_shapes_the_result_of_highlights() {
    let src = Rgb32f::from_fn(32, 16, |_, _| [2.0; 3]);
    for highlights in [-50.0, 50.0] {
        let mut s = hdr_on(2.0);
        s.process = lightcraft_develop::Process::V47.version();
        s.light.highlights = highlights;
        let neutral = deep(&src, &s, OutputDepth::F32Hdr)[0];
        assert!((1.0..4.0).contains(&neutral));
        for whites in [-50.0, 50.0] {
            s.light.whites = whites;
            let value = deep(&src, &s, OutputDepth::F32Hdr)[0];
            let t = (neutral - 1.0) / 3.0;
            let expected = neutral + 3.0 * (whites as f32 / 100.0) * t * (1.0 - t);
            assert!((value - expected).abs() < 1e-4, "{highlights} {whites}: {value} vs {expected}");
        }
    }
}

#[test]
fn hdr_whites_on_a_per_channel_profile_curve_shapes_the_channel_above_white() {
    // A saturated red whose largest ProPhoto channel tones past SDR white while its luminance stays below it. With an
    // imported profile's curve per channel, Whites shapes that channel's headroom as the curve itself does (the
    // smallest channel and the luminance stay below white and keep their tone); on the luminance tone map nothing is
    // above white, so Whites leaves the HDR part alone.
    use lightcraft_develop::Process;
    let camera_tone = crate::tone::default_raw_camera_tone();
    let rgb = SourceInfo { raw: true, camera_tone, camera_tone_rgb: true, ..Default::default() };
    let lum = SourceInfo { camera_tone_rgb: false, ..rgb.clone() };
    let req = RenderRequest { depth: OutputDepth::F32Hdr, ..RenderRequest::fit(8, 8) };
    let sample = |info: &SourceInfo, level: f32, process: Process, whites: f64| {
        let src = Rgb32f::from_fn(8, 8, |_, _| [level, level * 0.12, level * 0.04]);
        let mut s = hdr_on(2.0);
        s.process = process.version();
        s.light.whites = whites;
        match render(&src, info, &s, &req).deep.unwrap().samples {
            DeepSamples::F32(v) => [v[0], v[1], v[2]],
            _ => panic!("expected float samples"),
        }
    };
    let max = |c: [f32; 3]| c[0].max(c[1]).max(c[2]);
    // (the render is linear sRGB)
    let luminance = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    let order = |c: [f32; 3]| (c[0] >= c[1], c[1] >= c[2], c[0] >= c[2]);
    let mut crossed = 0;
    for level in [0.8f32, 1.2, 1.6, 2.0] {
        let mid = sample(&rgb, level, Process::V47, 0.0);
        assert_eq!(mid, sample(&rgb, level, Process::V41, 0.0), "{level}: V47 without Whites renders as V41");
        let flat = sample(&lum, level, Process::V47, 0.0);
        if max(mid) <= 1.0 || luminance(flat) >= 1.0 || luminance(mid) >= 1.0 {
            continue;
        }
        crossed += 1;
        let (low, high) = (sample(&rgb, level, Process::V47, -100.0), sample(&rgb, level, Process::V47, 100.0));
        assert!(max(low) < max(mid) && max(mid) < max(high) && max(high) <= 4.0, "{level}: {low:?} {mid:?} {high:?}");
        assert!([low, high].iter().all(|c| order(*c) == order(mid) && c.iter().all(|v| v.is_finite() && *v >= 0.0)), "{level}");
        for w in [-100.0, 100.0] {
            assert_eq!(sample(&lum, level, Process::V47, w), sample(&lum, level, Process::V41, w), "{level} {w}: luminance below white");
        }
    }
    assert!(crossed > 0, "no level puts one channel above white and the luminance below it");
}
