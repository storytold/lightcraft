//! Sampling commands: Point Color, the targeted adjustment tool, red eye.

use serde_json::json;

use crate::Session;

fn demo() -> Session {
    Session::with_demo()
}

fn active_dev(s: &Session) -> lightcraft_develop::DevelopSettings {
    (*s.develop_of(s.active().unwrap()).unwrap()).clone()
}

/// Spread of the channels (a saturation proxy) at normalized `(x, y)`.
fn chroma_at(img: &lightcraft_raster::Rgba8, x: f64, y: f64) -> i32 {
    let p = img.data[(img.height as f64 * y) as usize * img.width + (img.width as f64 * x) as usize];
    p[0].max(p[1]).max(p[2]) as i32 - p[0].min(p[1]).min(p[2]) as i32
}

#[test]
fn point_color_pick_and_adjust() {
    let mut s = demo();
    let id = s.active().unwrap();
    let before = s.render_now(id, 384, 384).unwrap().image;
    let r = s.execute("pointColor.pick", &json!({"x": 0.5, "y": 0.08})).unwrap();
    assert_eq!(r["index"], 0);
    let d = active_dev(&s);
    assert_eq!(d.point_colors.len(), 1);
    assert!(d.point_colors[0].chroma > 0.01, "the sky has colour: {r}");
    // the sample's sliders are develop controls (and listed as such)
    s.execute("develop.set", &json!({"control": "pointColor.0.satShift", "value": -100})).unwrap();
    assert_eq!(active_dev(&s).point_colors[0].sat_shift, -100.0);
    let ctl = s.execute("develop.controls", &json!({"section": "pointColor"})).unwrap();
    assert!(ctl.as_array().unwrap().iter().any(|c| c["id"] == "pointColor.0.satShift" && c["value"] == -100.0), "{ctl}");
    // the picked colour is desaturated in the render
    let after = s.render_now(id, 384, 384).unwrap().image;
    assert!(
        chroma_at(&after, 0.5, 0.08) + 8 < chroma_at(&before, 0.5, 0.08),
        "{} vs {}",
        chroma_at(&after, 0.5, 0.08),
        chroma_at(&before, 0.5, 0.08)
    );
    // at most 8 samples; delete
    for _ in 0..7 {
        s.execute("pointColor.pick", &json!({"x": 0.3, "y": 0.5})).unwrap();
    }
    assert!(s.execute("pointColor.pick", &json!({"x": 0.3, "y": 0.5})).is_err());
    s.execute("pointColor.delete", &json!({"index": 3})).unwrap();
    assert_eq!(active_dev(&s).point_colors.len(), 7);
    // survives the settings JSON (what the catalog and XMP sidecars store)
    let d = active_dev(&s);
    assert_eq!(lightcraft_develop::DevelopSettings::from_json(&d.to_json()).unwrap(), d);
}

#[test]
fn red_eye_commands_and_controls() {
    let mut s = demo();
    let r = s.execute("redeye.add", &json!({"center": [0.3, 0.4], "rx": 0.03, "ry": 0.02})).unwrap();
    assert_eq!(r["index"], 0);
    s.execute("redeye.add", &json!({"center": [0.6, 0.4], "rx": 0.03, "ry": 0.02, "darken": 80})).unwrap();
    let d = active_dev(&s);
    assert_eq!(d.red_eye.len(), 2);
    assert_eq!((d.red_eye[0].pupil_size, d.red_eye[0].darken, d.red_eye[1].darken), (50.0, 50.0, 80.0));
    // per-eye sliders are develop controls
    s.execute("develop.set", &json!({"values": {"redEye.1.pupilSize": 70, "redEye.0.darken": 140}})).unwrap();
    let d = active_dev(&s);
    assert_eq!((d.red_eye[1].pupil_size, d.red_eye[0].darken), (70.0, 100.0));
    let ctl = s.execute("develop.controls", &json!({"section": "redEye"})).unwrap();
    assert_eq!(ctl.as_array().unwrap().len(), 4, "{ctl}");
    // the render runs with eyes (detection falls back gracefully on a photo without red pupils)
    let id = s.active().unwrap();
    assert!(s.render_now(id, 200, 200).is_ok());
    s.execute("redeye.delete", &json!({"index": 0})).unwrap();
    assert_eq!(active_dev(&s).red_eye.len(), 1);
    assert!(s.execute("redeye.delete", &json!({"index": 5})).is_err());
    assert!(s.execute("redeye.add", &json!({"rx": 0.03})).is_err());
    // at most MAX_RED_EYES: every pixel goes through every eye (issue #2556)
    while active_dev(&s).red_eye.len() < lightcraft_develop::MAX_RED_EYES {
        s.execute("redeye.add", &json!({"center": [0.5, 0.5], "rx": 0.01, "ry": 0.01})).unwrap();
    }
    assert!(s.execute("redeye.add", &json!({"center": [0.5, 0.5], "rx": 0.01, "ry": 0.01})).is_err());
    assert_eq!(active_dev(&s).red_eye.len(), lightcraft_develop::MAX_RED_EYES);
    let d = active_dev(&s);
    assert_eq!(lightcraft_develop::DevelopSettings::from_json(&d.to_json()).unwrap(), d);
}

#[test]
fn pet_eye_catchlight_command() {
    let mut s = demo();
    s.execute("redeye.add", &json!({"center": [0.3, 0.4], "rx": 0.03, "ry": 0.03})).unwrap();
    s.execute("redeye.add", &json!({"center": [0.6, 0.4], "rx": 0.03, "ry": 0.03, "pet": true})).unwrap();
    assert!(s.execute("redeye.catchlight", &json!({"index": 0})).is_err(), "red eyes have no catchlight");
    s.execute("redeye.catchlight", &json!({"index": 1})).unwrap();
    assert_eq!(active_dev(&s).red_eye[1].catchlight, Some(lightcraft_geom::Point::new(-0.35, -0.35)));
    s.execute("redeye.catchlight", &json!({"index": 1, "offset": [0.2, -3.0]})).unwrap();
    assert_eq!(active_dev(&s).red_eye[1].catchlight, Some(lightcraft_geom::Point::new(0.2, -1.0)));
    s.execute("redeye.catchlight", &json!({"index": 1, "on": false})).unwrap();
    assert_eq!(active_dev(&s).red_eye[1].catchlight, None);
}

#[test]
fn targeted_adjustment_never_drives_a_point_past_its_neighbour() {
    let mut s = demo();
    s.execute("develop.targeted", &json!({"target": "curve", "channel": "master", "x": 0.4, "y": 0.62, "delta": 0})).unwrap();
    let x0 = active_dev(&s).curve.master.iter().find(|q| q.x > 0.01 && q.x < 0.99).map(|q| q.x).unwrap();
    // a point a little lighter than the sample, too far to be the one moved
    s.execute("develop.reset", &json!({})).unwrap();
    let n = x0 + 0.04;
    s.execute("develop.curve", &json!({"channel": "master", "points": [[0.0, 0.0], [n, n], [1.0, 1.0]]})).unwrap();
    for _ in 0..8 {
        s.execute("develop.targeted", &json!({"target": "curve", "channel": "master", "x": 0.4, "y": 0.62, "delta": 10})).unwrap();
    }
    let m = active_dev(&s).curve.master;
    assert_eq!(m.len(), 4, "{m:?}");
    for w in m.windows(2) {
        assert!(w[1].y >= w[0].y - 1e-9, "the tones turn round: {m:?}");
    }
    assert!((m[1].y - n).abs() < 1e-9, "the drag takes the point up to its neighbour: {m:?}");
}

#[test]
fn targeted_adjustment_leaves_a_point_already_past_its_neighbour_where_it_is() {
    let mut s = demo();
    s.execute("develop.targeted", &json!({"target": "curve", "channel": "master", "x": 0.4, "y": 0.62, "delta": 0})).unwrap();
    let x0 = active_dev(&s).curve.master.iter().find(|q| q.x > 0.01 && q.x < 0.99).map(|q| q.x).unwrap();
    // A wave drawn on purpose: the point at the sample sits above its lighter neighbour.
    s.execute("develop.reset", &json!({})).unwrap();
    let pts = [[0.0, 0.0], [x0, 0.9], [(x0 + 1.0) / 2.0, 0.4], [1.0, 1.0]];
    s.execute("develop.curve", &json!({"channel": "master", "points": pts})).unwrap();
    s.execute("develop.targeted", &json!({"target": "curve", "channel": "master", "x": 0.4, "y": 0.62, "delta": 1})).unwrap();
    let m = active_dev(&s).curve.master;
    // No further up, and not snapped down to its neighbour.
    assert!((m[1].y - 0.9).abs() < 1e-9, "{m:?}");
    s.execute("develop.targeted", &json!({"target": "curve", "channel": "master", "x": 0.4, "y": 0.62, "delta": -60})).unwrap();
    assert!((active_dev(&s).curve.master[1].y - (0.9 - 60.0 / 255.0)).abs() < 1e-9);
}

/// The master curve after a targeted drag of `delta` levels, from the points `pts` makes of the sampled input.
/// They are stored as given, as `develop.merge` does.
fn drag_stored_points(pts: impl Fn(f64) -> Vec<(f64, f64)>, delta: f64) -> (f64, Vec<lightcraft_geom::Point>) {
    let mut s = demo();
    s.execute("develop.targeted", &json!({"target": "curve", "channel": "master", "x": 0.4, "y": 0.62, "delta": 0})).unwrap();
    let x0 = active_dev(&s).curve.master.iter().find(|q| q.x > 0.01 && q.x < 0.99).map(|q| q.x).unwrap();
    s.execute("develop.reset", &json!({})).unwrap();
    let id = s.active().unwrap();
    let mut d = active_dev(&s);
    d.curve.master = pts(x0).into_iter().map(|(x, y)| lightcraft_geom::Point::new(x, y)).collect();
    s.set_develop(id, d, "Stored points").unwrap();
    s.execute("develop.targeted", &json!({"target": "curve", "channel": "master", "x": 0.4, "y": 0.62, "delta": delta})).unwrap();
    (x0, active_dev(&s).curve.master)
}

/// The neighbours are the next points along the curve, whatever order they are stored in.
#[test]
fn targeted_adjustment_finds_the_neighbours_of_unsorted_points() {
    let (x0, m) = drag_stored_points(|x| vec![(0.0, 0.0), (1.0, 1.0), (x, 0.5), ((x + 1.0) / 2.0, 0.6)], -25.5);
    let p = m.iter().find(|q| (q.x - x0).abs() < 1e-6).unwrap();
    assert!((p.y - 0.4).abs() < 1e-9, "{m:?}");
}

/// A point stored twice is one point of the curve: its copy is not a neighbour that holds it.
#[test]
fn targeted_adjustment_moves_a_point_stored_twice() {
    for delta in [25.5, -25.5] {
        let (x0, m) = drag_stored_points(|x| vec![(0.0, 0.0), (x, 0.5), (x, 0.5), (1.0, 1.0)], delta);
        assert_eq!(m.len(), 3, "{m:?}");
        assert!((m[1].x - x0).abs() < 1e-6 && (m[1].y - (0.5 + delta / 255.0)).abs() < 1e-9, "{m:?}");
    }
}

/// The point at the sample moves, not a darker one that is also within reach.
#[test]
fn targeted_adjustment_moves_the_closest_point() {
    let (x0, m) = drag_stored_points(|x| vec![(0.0, 0.0), (x, 0.5), (x - 0.02, 0.2), (1.0, 1.0)], 25.5);
    assert_eq!(m.len(), 4, "{m:?}");
    assert!((m[1].x - (x0 - 0.02)).abs() < 1e-6 && (m[1].y - 0.2).abs() < 1e-9, "the darker point stays: {m:?}");
    assert!((m[2].x - x0).abs() < 1e-6 && (m[2].y - 0.6).abs() < 1e-9, "{m:?}");
}

#[test]
fn targeted_adjustment_on_curve_and_mixer() {
    let mut s = demo();
    // the bright sky lies in the upper regions of the parametric curve
    let r = s.execute("develop.targeted", &json!({"target": "curve", "x": 0.5, "y": 0.35, "delta": 20})).unwrap();
    let (k, v) = r.as_object().unwrap().iter().next().map(|(k, v)| (k.clone(), v.clone())).unwrap();
    assert!(k == "curve.lights" || k == "curve.highlights", "{r}");
    assert_eq!(v, 20.0);
    assert_eq!(lightcraft_develop::controls::get(&active_dev(&s), &k), Some(20.0));
    // the dark trees in the lower ones
    let r = s.execute("develop.targeted", &json!({"target": "curve", "x": 0.4, "y": 0.62, "delta": -10})).unwrap();
    assert!(r.get("curve.shadows").is_some() || r.get("curve.darks").is_some(), "{r}");
    // point curve: a point appears at the sampled input, raised by delta levels
    s.execute("develop.targeted", &json!({"target": "curve", "channel": "master", "x": 0.5, "y": 0.35, "delta": 12.75})).unwrap();
    let m = active_dev(&s).curve.master;
    assert_eq!(m.len(), 3);
    assert!((m[1].y - m[1].x - 0.05).abs() < 1e-6, "{m:?}");
    // a second step moves the same point
    s.execute("develop.targeted", &json!({"target": "curve", "channel": "master", "x": 0.5, "y": 0.35, "delta": 12.75})).unwrap();
    assert_eq!(active_dev(&s).curve.master.len(), 3);
    // colour mixer: the purple sky's bands lose saturation, the dominant one by the full delta (on V17, whose mixer
    // bands the B&W mix below shares; V22's are `targeted_mixer_follows_the_v22_bands`)
    s.execute("develop.merge", &json!({"settings": {"process": lightcraft_develop::Process::V17.version().0}})).unwrap();
    let r = s.execute("develop.targeted", &json!({"target": "sat", "x": 0.5, "y": 0.1, "delta": -30})).unwrap();
    let o = r.as_object().unwrap();
    assert!(!o.is_empty() && o.keys().all(|k| k.starts_with("mixer.") && k.ends_with(".sat")), "{r}");
    assert!(o.values().any(|v| v.as_f64() == Some(-30.0)), "{r}");
    assert!(o.values().all(|v| v.as_f64().unwrap() < 0.0));
    let top_band = |o: &serde_json::Map<String, serde_json::Value>| {
        let (k, _) = o.iter().max_by(|a, b| a.1.as_f64().unwrap().abs().total_cmp(&b.1.as_f64().unwrap().abs())).unwrap();
        k.split('.').nth(1).unwrap().to_string()
    };
    let sky_band = top_band(o);
    assert!(s.execute("develop.targeted", &json!({"target": "nope", "x": 0.5, "y": 0.5, "delta": 1})).is_err());
    // a B&W profile's photo: the Luminance targeted adjustment moves its B&W mix, as the panel shows
    s.execute("develop.profile", &json!({"id": "lc.bw.mono-rich"})).unwrap();
    let r = s.execute("develop.targeted", &json!({"target": "lum", "x": 0.5, "y": 0.1, "delta": 10})).unwrap();
    let o = r.as_object().unwrap();
    assert!(!o.is_empty() && o.keys().all(|k| k.starts_with("bw.")), "{r}");
    // ... the band of the sky's own colour, not of the grey the profile renders
    assert_eq!(top_band(o), sky_band, "{r}");
    // a B&W photo ignores a colour mixer left over from colour mode: the B&W mix sees the same colours, so the same
    // drag shares itself out over the bands the same way
    let neutral = o.clone();
    let zero: serde_json::Map<String, serde_json::Value> = neutral.keys().map(|k| (k.clone(), json!(0))).collect();
    s.execute("develop.set", &json!({ "values": zero })).unwrap();
    let shift: serde_json::Map<String, serde_json::Value> =
        lightcraft_develop::MIXER_BANDS.iter().map(|b| (format!("mixer.{b}.hue"), json!(100))).collect();
    s.execute("develop.set", &json!({ "values": shift })).unwrap();
    let r = s.execute("develop.targeted", &json!({"target": "lum", "x": 0.5, "y": 0.1, "delta": 10})).unwrap();
    let shifted = r.as_object().unwrap();
    assert!(shifted.keys().all(|k| k.starts_with("bw.")), "{r}");
    assert_eq!(shifted, &neutral, "a leftover colour mixer does not change what the B&W mix sees");
}

/// Issue #730: on a raw whose camera has measured colour matrices the white-balance commands write Kelvin, mark
/// the scale, resolve the presets to their real temperatures, and turn a value still on the old relative scale into
/// the Custom Kelvin value that renders the same before applying an edit on top of it.
#[test]
fn white_balance_commands_write_kelvin_on_raws_whose_camera_has_matrices() {
    use lightcraft_catalog::{MediaKind, Op, Photo, Source};
    use lightcraft_develop::{DevelopSettings, WbMode, WbScale};
    let mut s = Session::new();
    let add = |s: &mut Session, name: &str, camera: &str, as_shot: (f64, f64)| {
        let id = s.catalog.alloc_photo_id();
        let mut p = Photo::new(id, Source::File { path: format!("/photos/{name}") }, name, "ARW", 64, 64, "2026-01-01T00:00:00");
        p.kind = MediaKind::Raw;
        p.meta.camera = camera.into();
        p.as_shot_wb = Some(as_shot);
        p.develop = std::sync::Arc::new(p.camera_defaults());
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id
    };
    let kelvin = add(&mut s, "a.arw", "SONY ILCE-7M3", (4986.0, -2.0));
    let relative = add(&mut s, "b.arw", "SONY DSC-R1", (6500.0, 0.0));
    let dev = |s: &Session, id| (*s.develop_of(id).unwrap()).clone();
    assert_eq!((dev(&s, kelvin).wb.scale, dev(&s, relative).wb.scale), (WbScale::Kelvin, WbScale::Legacy));

    // presets are real temperatures on the Kelvin raw, scaled around 6500 K = as shot on the other
    s.execute("library.select", &json!({"ids": [kelvin.0], "active": kelvin.0})).unwrap();
    let r = s.execute("develop.wb", &json!({"mode": "cloudy"})).unwrap();
    assert_eq!((r["temp"].as_f64(), r["tint"].as_f64()), (Some(6500.0), Some(10.0)));
    let d = dev(&s, kelvin);
    assert_eq!((d.wb.mode, d.wb.temp, d.wb.tint, d.wb.scale), (WbMode::Cloudy, 6500.0, 10.0, WbScale::Kelvin));
    s.execute("develop.wb", &json!({"mode": "tungsten"})).unwrap();
    assert_eq!(dev(&s, kelvin).wb.temp, 2850.0);
    s.execute("library.select", &json!({"ids": [relative.0], "active": relative.0})).unwrap();
    let r = s.execute("develop.wb", &json!({"mode": "cloudy"})).unwrap();
    assert!((r["temp"].as_f64().unwrap() - 6500.0 * 6500.0 / 5500.0).abs() < 1e-6, "{r}");
    assert_eq!(dev(&s, relative).wb.scale, WbScale::Legacy);

    // a slider edit on the Kelvin raw is Kelvin; the stored value says so
    s.execute("library.select", &json!({"ids": [kelvin.0], "active": kelvin.0})).unwrap();
    s.execute("develop.wb", &json!({"mode": "asShot"})).unwrap();
    s.execute("develop.set", &json!({"control": "wb.temp", "value": 5200})).unwrap();
    let d = dev(&s, kelvin);
    assert_eq!((d.wb.mode, d.wb.temp, d.wb.tint, d.wb.scale), (WbMode::Custom, 5200.0, -2.0, WbScale::Kelvin));
    let info = s.source_info(kelvin);
    assert_eq!(lightcraft_engine_effective(&info, &d), (5200.0, -2.0));

    // settings from an older catalog on the Kelvin raw: a relative Custom value (6500 = as shot) with no scale
    let mut old = DevelopSettings::for_raw(6500.0, 0.0);
    (old.wb.mode, old.wb.temp, old.wb.tint) = (WbMode::Custom, 5800.0, 3.0);
    s.set_develop(kelvin, old.clone(), "old").unwrap();
    let shown = lightcraft_engine_effective(&info, &old);
    let expect = lightcraft_pipeline::local::legacy_to_kelvin(5800.0, 3.0, (4986.0, -2.0));
    assert_eq!(shown, expect);
    assert!(shown.0 < 4986.0, "a warm relative shift is a lower Kelvin than as shot: {shown:?}");
    // nudging the tint converts the temperature to the Kelvin it rendered as, then applies the nudge
    s.execute("develop.adjust", &json!({"control": "wb.tint", "delta": 5})).unwrap();
    let d = dev(&s, kelvin);
    assert_eq!((d.wb.mode, d.wb.scale), (WbMode::Custom, WbScale::Kelvin));
    assert!((d.wb.temp - expect.0).abs() < 1e-6 && (d.wb.tint - (expect.1 + 5.0)).abs() < 1e-6, "{:?} vs {expect:?}", d.wb);
    // a relative preset value from an older catalog becomes a Custom value with its old look, not the preset's Kelvin
    let mut old = DevelopSettings::for_raw(6500.0, 0.0);
    (old.wb.mode, old.wb.temp, old.wb.tint) = (WbMode::Cloudy, 6500.0 * 6500.0 / 5500.0, 10.0);
    s.set_develop(kelvin, old.clone(), "old preset").unwrap();
    assert_eq!(lightcraft_engine_effective(&info, &old), lightcraft_pipeline::local::legacy_to_kelvin(old.wb.temp, 10.0, (4986.0, -2.0)));
    s.execute("develop.set", &json!({"control": "wb.tint", "value": 0})).unwrap();
    let d = dev(&s, kelvin);
    assert_eq!((d.wb.mode, d.wb.tint, d.wb.scale), (WbMode::Custom, 0.0, WbScale::Kelvin));
    assert!(d.wb.temp != 6500.0 && (d.wb.temp - lightcraft_pipeline::local::legacy_to_kelvin(old.wb.temp, 10.0, (4986.0, -2.0)).0).abs() < 1e-6);
    // a partial without a scale (an old preset, `develop.merge`) keeps the relative meaning on the Kelvin raw
    s.execute("develop.merge", &json!({"settings": {"wb": {"mode": "custom", "temp": 6500.0, "tint": 0.0}}})).unwrap();
    let d = dev(&s, kelvin);
    assert_eq!(d.wb.scale, WbScale::Legacy);
    assert_eq!(lightcraft_engine_effective(&info, &d), (4986.0, -2.0), "6500 / 0 without a scale is as shot");
    // Quick Develop on old settings: As Shot from an older catalog (no scale) nudges the Kelvin as-shot white, a
    // relative Custom value is converted to the Kelvin it rendered as first (never a Kelvin number read as relative)
    let mut old = DevelopSettings::for_raw(6500.0, 0.0);
    old.wb.mode = WbMode::AsShot;
    s.set_develop(kelvin, old, "old as shot").unwrap();
    s.execute("develop.quickAdjust", &json!({"control": "wb.temp", "delta": 100})).unwrap();
    let d = dev(&s, kelvin);
    assert_eq!((d.wb.mode, d.wb.temp, d.wb.tint, d.wb.scale), (WbMode::Custom, 5086.0, -2.0, WbScale::Kelvin));
    let mut old = DevelopSettings::for_raw(6500.0, 0.0);
    (old.wb.mode, old.wb.temp, old.wb.tint) = (WbMode::Custom, 5800.0, 3.0);
    s.set_develop(kelvin, old, "old custom").unwrap();
    s.execute("develop.quickAdjust", &json!({"control": "wb.tint", "delta": 5})).unwrap();
    let d = dev(&s, kelvin);
    assert_eq!((d.wb.mode, d.wb.scale), (WbMode::Custom, WbScale::Kelvin));
    assert!((d.wb.temp - expect.0).abs() < 1e-6 && (d.wb.tint - (expect.1 + 5.0)).abs() < 1e-6, "{:?} vs {expect:?}", d.wb);

    // reset: As Shot, on the Kelvin scale
    s.execute("develop.reset", &json!({})).unwrap();
    let d = dev(&s, kelvin);
    assert_eq!((d.wb.mode, d.wb.scale), (WbMode::AsShot, WbScale::Kelvin));
    assert!(!s.catalog.photo(kelvin).unwrap().is_edited());
}

fn lightcraft_engine_effective(info: &lightcraft_pipeline::SourceInfo, d: &lightcraft_develop::DevelopSettings) -> (f64, f64) {
    lightcraft_pipeline::local::effective_wb(info, d)
}

/// Issue #2910: a `develop.merge` white-balance partial that names only `temp` or only `tint` is resolved against
/// the photo, so the field the partial does not name keeps the look it had instead of being re-read on the
/// partial's scale. The partial's own number keeps the meaning an unmentioned scale always had (relative), and a
/// partial that says `scale: "kelvin"` is read in Kelvin.
#[test]
fn one_field_wb_partial_merge_keeps_the_other_field_on_its_scale() {
    use lightcraft_catalog::{MediaKind, Op, Photo, Source};
    use lightcraft_develop::{DevelopSettings, WbMode, WbScale};
    let mut s = Session::new();
    let add = |s: &mut Session, name: &str, format: &str, camera: &str, as_shot: (f64, f64)| {
        let id = s.catalog.alloc_photo_id();
        let mut p = Photo::new(id, Source::File { path: format!("/photos/{name}") }, name, format, 64, 64, "2026-01-01T00:00:00");
        p.kind = MediaKind::Raw;
        p.meta.camera = camera.into();
        p.as_shot_wb = Some(as_shot);
        p.develop = std::sync::Arc::new(p.camera_defaults());
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id
    };
    let as_shot = (4986.0, -2.0);
    let kelvin = add(&mut s, "a.arw", "ARW", "SONY ILCE-7M3", as_shot);
    let relative = add(&mut s, "b.sr2", "SR2", "SONY DSC-R1", (6500.0, 0.0));
    let dev = |s: &Session, id| (*s.develop_of(id).unwrap()).clone();
    let l2k = |t, ti| lightcraft_pipeline::local::legacy_to_kelvin(t, ti, as_shot);
    let k2l = |t, ti| lightcraft_pipeline::local::kelvin_to_legacy(t, ti, as_shot).unwrap();
    // two whites this close in (u, v) read as the same colour change; the bug's re-read of one kept field moves
    // the white by ~8e-4 here, so a same-white check with this tolerance catches it
    let close = |a: (f64, f64), b: (f64, f64)| {
        let (au, av) = lightcraft_color::cct::xy_to_uv(lightcraft_color::cct::temp_tint_to_xy(a.0, a.1));
        let (bu, bv) = lightcraft_color::cct::xy_to_uv(lightcraft_color::cct::temp_tint_to_xy(b.0, b.1));
        (au - bu).hypot(av - bv) < 2e-4
    };
    // a stored white balance equal to an expected conversion, forgiving the last bits of the two code paths and
    // the round-trip of the scale conversions; the bug moved the tint by 2+ units, far outside this
    let nearly = |wb: &lightcraft_develop::WhiteBalance, want: &(f64, f64), why: &str| {
        assert!((wb.temp - want.0).abs() < 1.0 && (wb.tint - want.1).abs() < 0.5, "{why}: {wb:?} vs {want:?}");
    };
    s.execute("library.select", &json!({"ids": [kelvin.0], "active": kelvin.0})).unwrap();

    // a temp-only partial on a photo edited in Kelvin: the tint keeps its Kelvin look (the bug re-read it as a
    // relative shift and moved the green/magenta balance although the partial never touched tint)
    let edited = DevelopSettings {
        wb: lightcraft_develop::WhiteBalance { mode: WbMode::Custom, temp: 5000.0, tint: 12.0, scale: WbScale::Kelvin },
        ..DevelopSettings::for_raw(as_shot.0, as_shot.1)
    };
    s.set_develop(kelvin, edited.clone(), "kelvin edit").unwrap();
    s.execute("develop.merge", &json!({"settings": {"wb": {"temp": 5800.0}}})).unwrap();
    let d = dev(&s, kelvin);
    let keep = k2l(5000.0, 12.0);
    assert_eq!(d.wb.scale, WbScale::Kelvin, "the photo goes back on the scale it is edited on: {:?}", d.wb);
    nearly(&d.wb, &l2k(5800.0, keep.1), "the partial's number keeps the meaning an unmarked scale always had");
    // restating the photo's own temperature (the value it carries on the scale an unmarked partial means) leaves
    // its white exactly where it was: on main the kept tint was re-read as a relative shift, drifting the white
    s.set_develop(kelvin, edited.clone(), "kelvin edit").unwrap();
    let look = lightcraft_engine_effective(&s.source_info(kelvin), &edited);
    s.execute("develop.merge", &json!({"settings": {"wb": {"temp": keep.0}}})).unwrap();
    let again = lightcraft_engine_effective(&s.source_info(kelvin), &dev(&s, kelvin));
    assert!(close(look, again), "a restated one-field partial leaves the white alone: {look:?} -> {again:?}");
    // and the reverse: a tint-only partial keeps the temperature's look
    s.execute("develop.merge", &json!({"settings": {"wb": {"tint": -20.0}}})).unwrap();
    let d = dev(&s, kelvin);
    nearly(&d.wb, &l2k(keep.0, -20.0), "a tint-only partial keeps the temperature's look");
    // a partial that names its scale is read on it: the same temperature asked for in Kelvin, kept tint unharmed
    s.set_develop(kelvin, edited.clone(), "kelvin edit").unwrap();
    s.execute("develop.merge", &json!({"settings": {"wb": {"temp": 5800.0, "scale": "kelvin"}}})).unwrap();
    let d = dev(&s, kelvin);
    assert_eq!((d.wb.mode, d.wb.temp, d.wb.tint, d.wb.scale), (WbMode::Custom, 5800.0, 12.0, WbScale::Kelvin), "{:?}", d.wb);

    // from As Shot as well: the as-shot tint keeps its meaning (the bug read it as a relative shift from as shot)
    s.execute("develop.merge", &json!({"settings": {"wb": {"mode": "asShot"}}})).unwrap();
    s.execute("develop.merge", &json!({"settings": {"wb": {"temp": 5800.0}}})).unwrap();
    let d = dev(&s, kelvin);
    nearly(&d.wb, &l2k(5800.0, 0.0), "the as-shot tint keeps its meaning");
    assert_eq!(d.wb.scale, WbScale::Kelvin);

    // A mode that answers its own white (As Shot, or a named preset on a raw edited in Kelvin) ignores the numbers
    // stored on the photo, so a one-field partial naming its scale landed on a white balance that stored the number
    // where no render would read it: the panel showed 5800 while the photo stayed at as shot. The white the photo
    // really renders is written out as Custom values first, so the named number means what it says and the field the
    // partial leaves out carries that same white (review of #2952).
    let as_shot_photo = DevelopSettings {
        wb: lightcraft_develop::WhiteBalance { mode: WbMode::AsShot, temp: 4986.0, tint: -2.0, scale: WbScale::Kelvin },
        ..DevelopSettings::for_raw(as_shot.0, as_shot.1)
    };
    s.set_develop(kelvin, as_shot_photo.clone(), "as shot").unwrap();
    assert_eq!(lightcraft_engine_effective(&s.source_info(kelvin), &as_shot_photo), as_shot, "as shot renders the file's own white");
    s.execute("develop.merge", &json!({"settings": {"wb": {"temp": 5800.0, "scale": "kelvin"}}})).unwrap();
    let d = dev(&s, kelvin);
    assert_eq!((d.wb.mode, d.wb.temp, d.wb.tint, d.wb.scale), (WbMode::Custom, 5800.0, -2.0, WbScale::Kelvin), "{:?}", d.wb);
    assert_eq!(lightcraft_engine_effective(&s.source_info(kelvin), &d), (5800.0, -2.0), "the temperature the partial asked for renders");
    // the tint side of the same hole
    s.set_develop(kelvin, as_shot_photo.clone(), "as shot").unwrap();
    s.execute("develop.merge", &json!({"settings": {"wb": {"tint": 20.0, "scale": "kelvin"}}})).unwrap();
    let d = dev(&s, kelvin);
    assert_eq!((d.wb.mode, d.wb.temp, d.wb.tint, d.wb.scale), (WbMode::Custom, as_shot.0, 20.0, WbScale::Kelvin), "{:?}", d.wb);
    assert_eq!(lightcraft_engine_effective(&s.source_info(kelvin), &d), (as_shot.0, 20.0));
    // a named preset mode answers its own Kelvin white on such a raw, so its numbers are swallowed the same way
    let preset_photo = DevelopSettings {
        wb: lightcraft_develop::WhiteBalance { mode: WbMode::Cloudy, temp: 4986.0, tint: -2.0, scale: WbScale::Kelvin },
        ..DevelopSettings::for_raw(as_shot.0, as_shot.1)
    };
    s.set_develop(kelvin, preset_photo.clone(), "cloudy").unwrap();
    let cloudy = lightcraft_engine_effective(&s.source_info(kelvin), &preset_photo);
    assert_ne!(cloudy, (4986.0, -2.0), "the preset mode renders its own white, not the stored numbers");
    s.execute("develop.merge", &json!({"settings": {"wb": {"temp": 5800.0, "scale": "kelvin"}}})).unwrap();
    let d = dev(&s, kelvin);
    assert_eq!((d.wb.mode, d.wb.temp, d.wb.tint, d.wb.scale), (WbMode::Custom, 5800.0, cloudy.1, WbScale::Kelvin), "{:?}", d.wb);
    assert_eq!(lightcraft_engine_effective(&s.source_info(kelvin), &d), (5800.0, cloudy.1), "the kept tint is that white's own tint");
    // `Auto` resolves its gray when the mode is set and reads its stored numbers back: its mode stays, nothing frozen
    let auto_photo = DevelopSettings {
        wb: lightcraft_develop::WhiteBalance { mode: WbMode::Auto, temp: 5100.0, tint: 3.0, scale: WbScale::Kelvin },
        ..DevelopSettings::for_raw(as_shot.0, as_shot.1)
    };
    // (stored as given: Auto numbers set this way are not worked out on the photo, which has no pixels here)
    s.set_develop_keeping_wb(kelvin, auto_photo, "auto").unwrap();
    s.execute("develop.merge", &json!({"settings": {"wb": {"temp": 5800.0, "scale": "kelvin"}}})).unwrap();
    let d = dev(&s, kelvin);
    assert_eq!((d.wb.mode, d.wb.temp, d.wb.tint), (WbMode::Auto, 5800.0, 3.0), "{:?}", d.wb);
    // a partial that names a mode stays authoritative: naming `asShot` puts the photo back on the file's white
    s.set_develop(kelvin, as_shot_photo.clone(), "as shot").unwrap();
    s.execute("develop.merge", &json!({"settings": {"wb": {"mode": "asShot", "temp": 5800.0, "scale": "kelvin"}}})).unwrap();
    let d = dev(&s, kelvin);
    assert_eq!((d.wb.mode, lightcraft_engine_effective(&s.source_info(kelvin), &d)), (WbMode::AsShot, as_shot), "{:?}", d.wb);
    // the same swallow on a source without the Kelvin scale (a raw with no matrices): the number was stored and read
    // by nothing there too, and now reaches the render
    s.execute("library.select", &json!({"ids": [relative.0], "active": relative.0})).unwrap();
    let before = dev(&s, relative);
    assert_eq!(lightcraft_engine_effective(&s.source_info(relative), &before), (6500.0, 0.0), "as shot on this body is 6500 / 0");
    s.execute("develop.merge", &json!({"settings": {"wb": {"temp": 5800.0}}})).unwrap();
    let d = dev(&s, relative);
    assert_eq!((d.wb.mode, d.wb.temp, d.wb.tint, d.wb.scale), (WbMode::Custom, 5800.0, 0.0, WbScale::Legacy), "{:?}", d.wb);
    assert_eq!(lightcraft_engine_effective(&s.source_info(relative), &d), (5800.0, 0.0), "the number the partial named renders");
    s.execute("library.select", &json!({"ids": [kelvin.0], "active": kelvin.0})).unwrap();

    // the other direction: an old relative Custom value (no scale) plus a Kelvin temp-only partial — the photo's
    // white balance is taken onto the Kelvin scale first, so the kept tint is the Kelvin value of the photo's look
    let old = DevelopSettings {
        wb: lightcraft_develop::WhiteBalance { mode: WbMode::Custom, temp: 5800.0, tint: 20.0, scale: WbScale::Legacy },
        ..DevelopSettings::for_raw(6500.0, 0.0)
    };
    s.set_develop(kelvin, old.clone(), "old relative").unwrap();
    let keep = l2k(5800.0, 20.0);
    assert!(!close((5800.0, 20.0), (keep.0, keep.1)), "the two readings really differ on this camera, so the next check can catch the bug");
    s.execute("develop.merge", &json!({"settings": {"wb": {"temp": 5800.0, "scale": "kelvin"}}})).unwrap();
    let d = dev(&s, kelvin);
    assert_eq!((d.wb.mode, d.wb.scale), (WbMode::Custom, WbScale::Kelvin), "{:?}", d.wb);
    nearly(&d.wb, &(5800.0, keep.1), "the kept tint is the old relative tint carried onto the Kelvin scale");

    // a partial naming both fields, or neither, behaves exactly as before
    s.execute("develop.merge", &json!({"settings": {"wb": {"mode": "custom", "temp": 6500.0, "tint": 0.0}}})).unwrap();
    let d = dev(&s, kelvin);
    assert_eq!(d.wb.scale, WbScale::Legacy, "a partial without a scale keeps the relative meaning");
    assert_eq!(lightcraft_engine_effective(&s.source_info(kelvin), &d), (as_shot.0, as_shot.1), "6500 / 0 without a scale is as shot");
    // the whole white balance arrives on the photo's scale when the partial says both fields and the scale
    s.execute("develop.merge", &json!({"settings": {"wb": {"mode": "custom", "temp": 5200.0, "tint": 7.0, "scale": "kelvin"}}})).unwrap();
    let d = dev(&s, kelvin);
    assert_eq!((d.wb.temp, d.wb.tint, d.wb.scale), (5200.0, 7.0, WbScale::Kelvin), "{:?}", d.wb);
    // a one-field partial on a photo edited on the relative scale (no Kelvin scale there): unchanged behaviour, stays relative
    s.execute("library.select", &json!({"ids": [relative.0], "active": relative.0})).unwrap();
    let before = dev(&s, relative);
    s.execute("develop.merge", &json!({"settings": {"wb": {"temp": 5800.0}}})).unwrap();
    let d = dev(&s, relative);
    assert_eq!((d.wb.temp, d.wb.tint, d.wb.scale), (5800.0, before.wb.tint, WbScale::Legacy), "{:?}", d.wb);
    // a non-white-balance partial merges through the same path unchanged
    let wb_before = dev(&s, relative).wb;
    s.execute("develop.merge", &json!({"settings": {"light": {"contrast": 20}}})).unwrap();
    let d = dev(&s, relative);
    assert_eq!(d.light.contrast, 20.0);
    assert_eq!(d.wb, wb_before, "the white balance is untouched");
}

/// The issue asks for one photo-aware merge in every caller that writes settings onto a photo, and that includes
/// `preset.apply`: a preset a person or an agent authors by hand can name a single white balance number, and on a
/// photo edited in Kelvin that demoted the field it never mentioned to the relative scale, exactly as
/// `develop.merge` did. Presets the app makes and the crs / Luminar importers name `mode`, `temp`, `tint` and
/// `scale` together, and those keep their old path through `Preset::apply` → `apply_partial` unchanged.
#[test]
fn one_field_wb_preset_apply_keeps_the_other_field_on_its_scale() {
    use lightcraft_catalog::{MediaKind, Op, Photo, Source};
    use lightcraft_develop::{DevelopSettings, WbMode, WbScale};
    let mut s = Session::new();
    let add = |s: &mut Session, name: &str, camera: &str, as_shot: (f64, f64)| {
        let id = s.catalog.alloc_photo_id();
        let mut p = Photo::new(id, Source::File { path: format!("/photos/{name}") }, name, "ARW", 64, 64, "2026-01-01T00:00:00");
        p.kind = MediaKind::Raw;
        p.meta.camera = camera.into();
        p.as_shot_wb = Some(as_shot);
        p.develop = std::sync::Arc::new(p.camera_defaults());
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id
    };
    let as_shot = (4986.0, -2.0);
    let kelvin = add(&mut s, "preset-wb.arw", "SONY ILCE-7M3", as_shot);
    let l2k = |t, ti| lightcraft_pipeline::local::legacy_to_kelvin(t, ti, as_shot);
    let k2l = |t, ti| lightcraft_pipeline::local::kelvin_to_legacy(t, ti, as_shot).unwrap();
    let nearly = |wb: &lightcraft_develop::WhiteBalance, want: &(f64, f64), why: &str| {
        assert!((wb.temp - want.0).abs() < 1.0 && (wb.tint - want.1).abs() < 0.5, "{why}: {wb:?} vs {want:?}");
    };
    s.execute("library.select", &json!({"ids": [kelvin.0], "active": kelvin.0})).unwrap();
    let edited = DevelopSettings {
        wb: lightcraft_develop::WhiteBalance { mode: WbMode::Custom, temp: 5000.0, tint: 12.0, scale: WbScale::Kelvin },
        ..DevelopSettings::for_raw(as_shot.0, as_shot.1)
    };
    s.set_develop(kelvin, edited.clone(), "kelvin edit").unwrap();

    // a hand-written preset naming one number: the tint it never mentions keeps its Kelvin look, instead of the
    // old path that stored 5800 and re-read the photo's +12 tint as a relative shift
    s.presets.push(lightcraft_develop::Preset {
        id: "user.temp-only".into(),
        name: "Temp only".into(),
        group: "User".into(),
        settings: json!({"wb": {"temp": 5800.0}}),
        favorite: false,
        builtin: false,
    });
    s.execute("preset.apply", &json!({"id": "user.temp-only"})).unwrap();
    let d = (*s.develop_of(kelvin).unwrap()).clone();
    let keep = k2l(5000.0, 12.0);
    assert_eq!(d.wb.mode, WbMode::Custom, "{:?}", d.wb);
    assert_eq!(d.wb.scale, WbScale::Kelvin, "the preset left the photo on the scale it is edited on: {:?}", d.wb);
    nearly(&d.wb, &l2k(5800.0, keep.1), "the preset's number keeps the meaning an unmarked scale always had");
    // an amount below 100 % blends between the photo's own white and the preset's, on one scale, and never
    // mentions the other field at all
    s.set_develop(kelvin, edited.clone(), "kelvin edit").unwrap();
    s.execute("preset.apply", &json!({"id": "user.temp-only", "amount": 50})).unwrap();
    let half = (*s.develop_of(kelvin).unwrap()).clone();
    let full = l2k(5800.0, keep.1);
    assert_eq!(half.wb.scale, WbScale::Kelvin, "{:?}", half.wb);
    assert!(half.wb.temp < 5000.0 && half.wb.temp > full.0, "between the photo's own white and the preset's: {:?}", half.wb);
    nearly(&half.wb, &(half.wb.temp, 12.0), "the tint the preset never named stays exactly the photo's");
    // the same number through `develop.merge` gives the same white: that is the point of one shared merge
    s.set_develop(kelvin, edited.clone(), "kelvin edit").unwrap();
    s.execute("develop.merge", &json!({"settings": {"wb": {"temp": 5800.0}}})).unwrap();
    let merged = (*s.develop_of(kelvin).unwrap()).clone();
    nearly(&merged.wb, &(d.wb.temp, d.wb.tint), "preset apply and develop.merge agree on a one-field white balance");
    // a preset made from the photo names the whole white balance: its own path, unchanged
    s.execute("preset.create", &json!({"name": "My kelvin look", "groups": ["whiteBalance"]})).unwrap();
    let made = s.presets.iter().find(|p| p.name == "My kelvin look").cloned().unwrap();
    let look = (*s.develop_of(kelvin).unwrap()).clone();
    s.execute("develop.merge", &json!({"settings": {"wb": {"mode": "asShot"}}})).unwrap();
    s.execute("preset.apply", &json!({"id": made.id})).unwrap();
    let back = (*s.develop_of(kelvin).unwrap()).clone();
    assert_eq!(back.wb, look.wb, "a preset made from the photo puts its whole white balance back: {:?} vs {:?}", back.wb, look.wb);
}

/// A preset applied to a photo goes through one function whether it is the `preset.apply` command, a thumbnail or
/// hover preview, or an import: a hand-written preset naming one white balance number (either one, on either
/// scale) gives the same settings in all three, on a photo edited in Kelvin and on one edited relative to its
/// as-shot white. Before, the previews (`Session::preset_applied`) and import called the source-free
/// `Preset::apply_on` / `Preset::apply` directly, which stored the number without the photo's as-shot white.
#[test]
fn one_field_wb_preset_gives_the_same_result_in_command_preview_and_import() {
    use lightcraft_catalog::{MediaKind, Op, Photo, Source};
    use lightcraft_develop::{Preset, WbMode, WbScale};
    let as_shot = (4986.0, -2.0);
    let photo = |camera: &str| {
        let mut p = Photo::new(
            lightcraft_catalog::PhotoId(1),
            Source::File { path: "/photos/one-field.arw".into() },
            "one-field.arw",
            "ARW",
            64,
            64,
            "2026-01-01T00:00:00",
        );
        p.kind = MediaKind::Raw;
        p.meta.camera = camera.into();
        p.as_shot_wb = Some(as_shot);
        p.develop = std::sync::Arc::new(p.camera_defaults());
        p
    };
    let one_field = |name: &str, wb: serde_json::Value| Preset {
        id: format!("user.{name}"),
        name: name.into(),
        group: "User".into(),
        settings: json!({ "wb": wb }),
        favorite: false,
        builtin: false,
    };
    let presets = [
        one_field("temp-only", json!({"temp": 5800.0})),
        one_field("tint-only", json!({"tint": 9.0})),
        // the reverse scale: numbers written in Kelvin on a photo edited relative to as shot, and the relative
        // scale named outright on a photo edited in Kelvin
        one_field("kelvin-temp", json!({"scale": "kelvin", "temp": 6500.0})),
        one_field("kelvin-tint", json!({"scale": "kelvin", "tint": 6.0})),
        one_field("relative-temp", json!({"scale": "legacy", "temp": 6800.0})),
    ];
    for (camera, kelvin_photo) in [("SONY ILCE-7M3", true), ("Nobody X1", false)] {
        assert_eq!(photo(camera).relative_wb(), !kelvin_photo, "{camera}");
        for preset in &presets {
            let mut s = Session::new();
            let p = photo(camera);
            let id = p.id;
            s.catalog.apply(Op::AddPhoto { photo: Box::new(p.clone()) }).unwrap();
            s.presets.push(preset.clone());
            let why = format!("{camera}, {}", preset.name);
            let before = (*s.develop_of(id).unwrap()).clone();
            assert_eq!(before.wb.mode, WbMode::AsShot, "{why}");

            // preview / hover
            let preview = s.preset_applied(id, preset, 1.0).unwrap();
            // command
            s.execute("library.select", &json!({"ids": [id.0], "active": id.0})).unwrap();
            s.execute("preset.apply", &json!({"id": preset.id})).unwrap();
            let command = (*s.develop_of(id).unwrap()).clone();
            // import (the photo is not in a catalog yet)
            let mut imported = p;
            s.import_defaults.raw_preset = Some(preset.id.clone());
            crate::import::apply_import_defaults(&s, &mut imported);

            assert_eq!(preview, command, "{why}: preview and command");
            assert_eq!(*imported.develop, command, "{why}: import and command");
            assert_eq!(command.wb.mode, WbMode::Custom, "{why}: the preset's number replaces As Shot: {:?}", command.wb);
            // a photo edited in Kelvin ends there; a relative one keeps the scale the preset names (as `develop.merge` does)
            let want_scale = if kelvin_photo || preset.name.starts_with("kelvin") { WbScale::Kelvin } else { WbScale::Legacy };
            assert_eq!(command.wb.scale, want_scale, "{why}: the photo stays on the scale it is edited on: {:?}", command.wb);
            assert_ne!(command.wb, before.wb, "{why}");
        }
    }
}

/// Zero Amount changes nothing, and not by being applied and undone: the photo keeps As Shot mode and every
/// setting, through the command and the preview, even for a preset whose preparation would write Custom values.
#[test]
fn zero_amount_preset_keeps_as_shot_mode_and_settings() {
    use lightcraft_catalog::{MediaKind, Op, Photo, Source};
    use lightcraft_develop::{Preset, WbMode};
    let mut s = Session::new();
    let id = s.catalog.alloc_photo_id();
    let mut p = Photo::new(id, Source::File { path: "/photos/zero.arw".into() }, "zero.arw", "ARW", 64, 64, "2026-01-01T00:00:00");
    p.kind = MediaKind::Raw;
    p.meta.camera = "SONY ILCE-7M3".into();
    p.as_shot_wb = Some((4986.0, -2.0));
    p.develop = std::sync::Arc::new(p.camera_defaults());
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let preset = Preset {
        id: "user.zero".into(),
        name: "Zero".into(),
        group: "User".into(),
        settings: json!({"wb": {"temp": 5800.0}, "light": {"exposure": 1.0}}),
        favorite: false,
        builtin: false,
    };
    s.presets.push(preset.clone());
    s.execute("library.select", &json!({"ids": [id.0], "active": id.0})).unwrap();
    let before = (*s.develop_of(id).unwrap()).clone();
    assert_eq!(before.wb.mode, WbMode::AsShot);
    for amount in [0.0, -1.0, f64::NAN] {
        assert_eq!(
            crate::presets::apply_preset_to_photo(&preset, &before, None, amount, &s.source_info(id), &|_| true).0,
            before,
            "preview at {amount}"
        );
        assert_eq!(s.preset_applied(id, &preset, amount).unwrap(), before, "panel preview at {amount}");
    }
    s.execute("preset.apply", &json!({"id": preset.id, "amount": 0})).unwrap();
    let after = (*s.develop_of(id).unwrap()).clone();
    assert_eq!(after, before);
    assert_eq!(after.wb.mode, WbMode::AsShot);
}

/// Process V18's curves read the curve stage (before Saturation, Vibrance and grading): a targeted drag puts its
/// point at that input, so the colour tools do not move it. Up to V17 the curves act on the output, and they do.
#[test]
fn targeted_curve_samples_where_the_process_applies_its_curves() {
    use lightcraft_develop::Process;
    let point_x = |process: Process, saturation: f64| {
        let mut s = demo();
        let merge = json!({"settings": {"process": process.version().0, "color": {"saturation": saturation}}});
        s.execute("develop.merge", &merge).unwrap();
        s.execute("develop.targeted", &json!({"target": "curve", "channel": "master", "x": 0.5, "y": 0.1, "delta": 12.75})).unwrap();
        active_dev(&s).curve.master[1].x
    };
    let (plain, saturated) = (point_x(Process::V18, 0.0), point_x(Process::V18, 100.0));
    assert!((plain - saturated).abs() < 1.5 / 255.0, "V18: {plain} vs {saturated}");
    let (plain, saturated) = (point_x(Process::V17, 0.0), point_x(Process::V17, 100.0));
    assert!((plain - saturated).abs() > 1.5 / 255.0, "V17 samples the output: {plain} vs {saturated}");
}

/// Process V22's mixer has bands of its own shape (Orange centred near OkLCh hue 52, Red narrower): a targeted drag
/// on a reddish skin tone (hue about 40) moves mostly Orange, the band that renders it under V22, where the earlier
/// bands also moved Red by about 0.7 of it (review on #4081).
#[test]
fn targeted_mixer_follows_the_v22_bands() {
    use lightcraft_develop::Process;
    let mut s = demo();
    s.execute("develop.merge", &json!({"settings": {"process": Process::V22.version().0}})).unwrap();
    // a saturated pixel of reddish skin-tone hue in the demo photo
    let img = s.render_now(s.active().unwrap(), 384, 384).unwrap().image;
    let (w, h) = (img.width, img.height);
    let at = (0..w * h)
        .find(|&i| {
            let p = img.data[i];
            let e = [p[0], p[1], p[2]].map(|v| lightcraft_color::transfer::srgb_to_linear(v as f32 / 255.0));
            let lin = lightcraft_color::SRGB.to_space(&lightcraft_color::REC2020).apply_f32(e);
            let [_, c, hue] = lightcraft_color::perceptual::lab_to_lch(lightcraft_color::perceptual::oklab_from_2020(lin));
            c > 0.04 && (37.0..41.0).contains(&hue.to_degrees().rem_euclid(360.0))
        })
        .expect("the demo photo has a skin-tone hue");
    let (x, y) = (((at % w) as f64 + 0.5) / w as f64, ((at / w) as f64 + 0.5) / h as f64);
    let r = s.execute("develop.targeted", &json!({"target": "sat", "x": x, "y": y, "delta": -30})).unwrap();
    let o = r.as_object().unwrap();
    let top = o.iter().max_by(|a, b| a.1.as_f64().unwrap().abs().total_cmp(&b.1.as_f64().unwrap().abs())).unwrap().0;
    assert_eq!(top, "mixer.orange.sat", "{r}");
    // V22's Red is narrower than the earlier one: it takes well under half of what Orange takes there (the earlier
    // bands give it about 0.7 of Orange's)
    let share = |band: &str| o.get(&format!("mixer.{band}.sat")).and_then(|v| v.as_f64()).unwrap_or(0.0).abs();
    assert!(share("red") < 0.5 * share("orange"), "{r}");
}

/// Turn the demo's purple sky green with RGB curves. From V18 the colour tools
/// see green. Earlier processes apply the curves only after the colour tools.
fn sky_session(process: lightcraft_develop::Process, green: bool) -> Session {
    use lightcraft_geom::Point;
    let mut s = demo();
    let mut d = active_dev(&s);
    d.process = process.version();
    if green {
        let flat = |level| vec![Point::new(0.0, level), Point::new(1.0, level)];
        d.curve.red = flat(0.55);
        d.curve.green = flat(0.75);
        d.curve.blue = flat(0.5);
    }
    s.set_develop(s.active().unwrap(), d, "Green sky").unwrap();
    s
}

#[test]
fn point_color_picks_the_hue_after_v18_curves() {
    use lightcraft_develop::Process;
    let pick = |mut s: Session| {
        s.execute("pointColor.pick", &json!({"x": 0.5, "y": 0.1})).unwrap();
        active_dev(&s).point_colors[0].hue
    };
    let sky = pick(sky_session(Process::V17, false));
    assert_eq!(pick(sky_session(Process::V17, true)), sky);
    let hue = pick(sky_session(Process::V18, true));
    assert!((120.0..165.0).contains(&hue), "expected green, got {hue} degrees (original {sky})");
}

/// The mixer drags by the hue its own stage sees. Up to V17 the curves act on the output, after the mixer, and from V22
/// the measured mixer stage comes before the curves, so under both it reads the sky as it is, not the curves' green. On
/// V18 and V19 the mixer follows the curves, as in 0.23.0 (#7576).
#[test]
fn targeted_mixer_uses_the_hue_that_reaches_it() {
    use lightcraft_develop::Process;
    let drag = |mut s: Session, target: &str| s.execute("develop.targeted", &json!({"target":target, "x":0.5, "y":0.1, "delta":10})).unwrap();
    for process in [Process::V17, Process::V22] {
        for target in ["hue", "sat", "lum"] {
            assert_eq!(drag(sky_session(process, true), target), drag(sky_session(process, false), target), "{process:?} {target}");
        }
    }
    for process in [Process::V18, Process::V19] {
        for target in ["hue", "sat", "lum"] {
            let changed = drag(sky_session(process, true), target);
            assert_eq!(changed[format!("mixer.green.{target}")], 10.0, "{process:?}: {changed}");
        }
    }
}

fn masked_sky(hue: f64, saturation: f64, color_sat: f64, exposure: f64) -> Session {
    use lightcraft_develop::{Mask, MaskComponent, MaskOp, MaskShape, Process};
    let mut s = sky_session(Process::V18, false);
    let mut d = active_dev(&s);
    let mut mask = Mask::default();
    mask.components.push(MaskComponent {
        name: None,
        op: MaskOp::Add,
        invert: false,
        shape: MaskShape::Radial { center: lightcraft_geom::Point::new(0.5, 0.1), rx: 0.25, ry: 0.25, angle: 0.0, feather: 0.0, invert: false },
    });
    mask.adjust.hue = hue;
    mask.adjust.saturation = saturation;
    mask.adjust.color_sat = color_sat;
    mask.adjust.exposure = exposure;
    d.masks.push(mask);
    s.set_develop(s.active().unwrap(), d, "Masked sky").unwrap();
    s
}

#[test]
fn color_tools_sample_before_local_color_but_after_local_exposure() {
    let sample = |mut s: Session| {
        let pick = s.execute("pointColor.pick", &json!({"x":0.5,"y":0.1})).unwrap();
        let drag = s.execute("develop.targeted", &json!({"target":"sat","x":0.5,"y":0.1,"delta":10})).unwrap();
        (pick, drag)
    };
    let plain = sample(masked_sky(0., 0., 0., 0.));
    for (h, s, t) in [(120., 0., 0.), (0., -80., 0.), (0., 0., 100.)] {
        assert_eq!(sample(masked_sky(h, s, t, 0.)), plain);
    }
    assert_ne!(sample(masked_sky(0., 0., 0., -2.)).0["lum"], plain.0["lum"]);
}

#[test]
fn point_color_samples_the_input_to_each_successive_point() {
    let mut s = sky_session(lightcraft_develop::Process::V18, true);
    let pick = |s: &mut Session| s.execute("pointColor.pick", &json!({"x":0.5,"y":0.1})).unwrap()["hue"].as_f64().unwrap();
    let first = pick(&mut s);
    let mut d = active_dev(&s);
    d.point_colors[0].hue_shift = 60.;
    s.set_develop(s.active().unwrap(), d, "Shift first point").unwrap();
    let second = pick(&mut s);
    assert!((second - first - 0.3_f64.to_degrees()).abs() < 0.1, "{first} -> {second}");
}

#[test]
fn targeted_bw_includes_local_hue_but_excludes_the_later_overlay() {
    let drag = |mut s: Session| {
        s.execute("develop.profile", &json!({"id":"lc.bw.mono-rich"})).unwrap();
        s.execute("develop.targeted", &json!({"target":"lum","x":0.5,"y":0.1,"delta":10})).unwrap()
    };
    let plain = drag(masked_sky(0., 0., 0., 0.));
    let shifted = drag(masked_sky(120., 0., 0., 0.));
    assert_ne!(plain, shifted);
    assert_eq!(shifted, drag(masked_sky(120., 0., 100., 0.)));
}

#[test]
fn future_process_samples_follow_the_resolved_render_order() {
    for version in [19, 20, 21, u32::MAX] {
        let mut s = sky_session(lightcraft_develop::Process::V18, true);
        let mut d = active_dev(&s);
        d.process = lightcraft_develop::ProcessVersion(version);
        s.set_develop(s.active().unwrap(), d, "Process").unwrap();
        let pick = s.execute("pointColor.pick", &json!({"x":0.5,"y":0.1})).unwrap();
        assert!((120.0..165.0).contains(&pick["hue"].as_f64().unwrap()), "{version} {pick}");
    }
}

#[test]
fn point_color_preserves_out_of_srgb_curve_output() {
    use lightcraft_color::perceptual::{lab_to_lch, oklab_from_2020};
    use lightcraft_geom::Point;
    let mut s = sky_session(lightcraft_develop::Process::V18, true);
    let mut d = active_dev(&s);
    let flat = |v| vec![Point::new(0., v), Point::new(1., v)];
    d.curve.red = flat(0.1);
    d.curve.green = flat(0.9);
    d.curve.blue = flat(0.1);
    // Constant channel curves give the same ProPhoto green throughout this patch.
    let rgb = lightcraft_pipeline::curve_stage::CurveStage::new(&d).unwrap().apply([0.2; 3]);
    let [l, c, h] = lab_to_lch(oklab_from_2020(rgb));
    s.set_develop(s.active().unwrap(), d, "Wide green").unwrap();
    s.execute("pointColor.pick", &json!({"x":0.5,"y":0.1})).unwrap();
    let p = active_dev(&s).point_colors[0];
    assert!((p.chroma - c as f64).abs() < 1e-4, "{} vs {c}", p.chroma);
    assert!((p.lum - l as f64).abs() < 1e-4);
    assert!((p.hue - h.to_degrees() as f64).abs() < 0.01);
}

#[test]
fn preset_create_fields_only_applies_the_selected_light_controls() {
    let mut s = demo();
    let id = s.active().unwrap();
    let before = s.presets.len();
    for fields in [json!([]), json!(["wb.temp"]), json!(["light.noSuchField"]), json!([1]), json!("light.shadows")] {
        assert!(s.execute("preset.create", &json!({"name":"Invalid", "fields":fields})).is_err());
    }
    assert!(s.execute("preset.create", &json!({"name":"Both", "groups":["light"], "fields":["light.shadows"]})).is_err());
    assert_eq!(s.presets.len(), before);
    s.execute("develop.merge", &json!({"settings":{"light":{"exposure":1.0,"shadows":25.0}}})).unwrap();
    let preset = s.execute("preset.create", &json!({"name":"Shadows only","fields":["light.shadows"]})).unwrap();
    s.execute("develop.merge", &json!({"settings":{"light":{"exposure":-0.5,"shadows":0.0}}})).unwrap();
    s.execute("preset.apply", &json!({"id":preset["id"]})).unwrap();
    let applied = s.develop_of(id).unwrap();
    assert_eq!(applied.light.shadows, 25.0);
    assert_eq!(applied.light.exposure, -0.5);
}

#[test]
fn preset_update_keeps_selected_light_fields_on_another_photo() {
    let mut s = demo();
    let source = s.active().unwrap();
    let target = s.visible().iter().copied().find(|id| *id != source).unwrap();
    s.execute("develop.merge", &json!({"settings":{"light":{"exposure":1.0,"shadows":25.0}}})).unwrap();
    let preset = s.execute("preset.create", &json!({"name":"Shadows only","fields":["light.shadows"]})).unwrap();
    s.execute("develop.merge", &json!({"settings":{"light":{"exposure":2.0,"shadows":-30.0}}})).unwrap();
    s.execute("preset.update", &json!({"id":preset["id"]})).unwrap();
    s.execute("library.select", &json!({"ids":[target.0]})).unwrap();
    s.execute("develop.merge", &json!({"settings":{"light":{"exposure":-0.5,"shadows":0.0,"blacks":15.0}}})).unwrap();
    let before = active_dev(&s).light;
    s.execute("preset.apply", &json!({"id":preset["id"]})).unwrap();
    let after = active_dev(&s).light;
    assert_eq!(after.shadows, -30.0);
    assert_eq!(after.exposure, before.exposure);
    assert_eq!(after.blacks, before.blacks);

    // Explicit group selection still intentionally replaces the whole Light group.
    s.execute("library.select", &json!({"ids":[source.0]})).unwrap();
    s.execute("preset.update", &json!({"id":preset["id"],"groups":["light"]})).unwrap();
    s.execute("library.select", &json!({"ids":[target.0]})).unwrap();
    s.execute("preset.apply", &json!({"id":preset["id"]})).unwrap();
    assert_eq!(active_dev(&s).light.exposure, 2.0);
}

#[test]
fn preset_create_null_options_are_absent() {
    let mut s = demo();
    let create = |s: &mut Session, params: serde_json::Value| {
        let id = s.execute("preset.create", &params).unwrap()["id"].clone();
        s.presets.iter().find(|p| id.as_str() == Some(p.id.as_str())).unwrap().settings.clone()
    };
    let default = create(&mut s, json!({"name":"Default"}));
    assert_eq!(create(&mut s, json!({"name":"Nulls","fields":null,"groups":null})), default);
    let groups = create(&mut s, json!({"name":"Light group","groups":["light"]}));
    assert_eq!(create(&mut s, json!({"name":"Null fields","fields":null,"groups":["light"]})), groups);
    let fields = create(&mut s, json!({"name":"Shadows","fields":["light.shadows"]}));
    assert_eq!(create(&mut s, json!({"name":"Null groups","fields":["light.shadows"],"groups":null})), fields);
}
