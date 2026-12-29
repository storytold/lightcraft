//! Convert Negative through the command layer: switching it on measures the scan, the preset and
//! choices are validated, the sliders are ordinary develop controls, the picker stores the film
//! base and the gray point, and copy / paste carries the conversion to the rest of a roll.

use serde_json::json;

use crate::Session;

fn negative(s: &Session) -> lightcraft_develop::Negative {
    s.develop_of(s.active().unwrap()).unwrap().negative.clone()
}

#[test]
fn switching_on_measures_and_settings_follow() {
    let mut s = Session::with_demo();
    assert!(!negative(&s).enabled);
    let r = s.execute("develop.negative", &json!({})).unwrap();
    assert_eq!(r["enabled"], true, "{r}");
    assert_eq!(r["presetName"], "Standard");
    let n = negative(&s);
    let m = n.measured.expect("measured when switched on");
    assert!((0..3).all(|ch| m.white[ch] < m.black[ch]), "{m:?}");
    // a preset by any spelling, the advanced choices by name ("" = the preset's)
    s.execute("develop.negative", &json!({"preset": "portra400", "advanced": true, "tone": "cinematic", "look": "", "wb": "warm"})).unwrap();
    let n = negative(&s);
    assert_eq!((n.preset.as_str(), n.advanced, n.tone.as_str(), n.wb.as_str()), ("Portra 400", true, "cinematic", "warm"));
    assert_eq!(n.measured, Some(m), "not measured again unless asked");
    // the sliders are develop controls
    s.execute("develop.set", &json!({"control": "negative.exposure", "value": 9})).unwrap();
    assert_eq!(negative(&s).exposure, 5.0, "clamped by its spec");
    // off keeps everything, so on again is the same conversion
    s.execute("develop.negative", &json!({"on": false})).unwrap();
    assert!(!negative(&s).enabled && negative(&s).measured == Some(m));
    // one undo step per change
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(negative(&s).enabled);
}

#[test]
fn bad_arguments_are_errors() {
    let mut s = Session::with_demo();
    for p in [
        json!({"preset": "Kodachrome 25"}),
        json!({"preset": 3}),
        json!({"tone": "spicy"}),
        json!({"look": 1}),
        json!({"border": 90}),
        json!({"border": "x"}),
    ] {
        assert!(s.execute("develop.negative", &p).is_err(), "{p}");
    }
    for p in [json!({}), json!({"x": 0.5}), json!({"x": 0.5, "y": 0.5, "target": "sky"})] {
        assert!(s.execute("develop.negativePick", &p).is_err(), "{p}");
    }
    assert!(!negative(&s).enabled, "nothing changed");
}

#[test]
fn the_picker_stores_the_base_and_the_gray_point() {
    let mut s = Session::with_demo();
    let r = s.execute("develop.negativePick", &json!({"x": 0.01, "y": 0.01})).unwrap();
    assert_eq!((r["enabled"].as_bool(), r["advanced"].as_bool()), (Some(true), Some(true)), "{r}");
    let n = negative(&s);
    let base = n.base.expect("a base");
    assert!(base.iter().all(|v| (0.0..=1.0).contains(v)), "{base:?}");
    assert!(n.measured.is_some());
    s.execute("develop.negativePick", &json!({"x": 2.0, "y": -1.0, "target": "gray"})).unwrap();
    assert!(negative(&s).gray.is_some(), "points outside the photo clamp to its edge");
    s.execute("develop.negative", &json!({"clearBase": true, "clearGray": true})).unwrap();
    let n = negative(&s);
    assert!(n.base.is_none() && n.gray.is_none());
}

/// A pick on the far edge reads the same neighborhood as a pick inside the last pixel row or column.
#[test]
fn a_pick_on_the_far_edge_reads_the_last_pixel() {
    use crate::media::SourceLevel;
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let (w, h) = (48usize, 32usize);
    let mut img = lightcraft_raster::Rgb32f::new(w, h);
    for (i, px) in img.data.iter_mut().enumerate() {
        let (x, y) = ((i % w) as f32, (i / w) as f32);
        *px = [0.1 + 0.8 * x / w as f32, 0.1 + 0.8 * y / h as f32, 0.5];
    }
    let img = std::sync::Arc::new(img);
    let info = lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() };
    s.media.insert_with_info(id, SourceLevel::Preview, img, info);
    let base = |s: &mut Session, x: f64, y: f64| {
        s.execute("develop.negativePick", &json!({"x": x, "y": y})).unwrap();
        negative(s).base.unwrap()
    };
    let inside_x = 1.0 - 0.25 / w as f64;
    let inside_y = 1.0 - 0.25 / h as f64;
    assert_eq!(base(&mut s, 1.0, 0.5), base(&mut s, inside_x, 0.5), "right edge");
    assert_eq!(base(&mut s, 0.5, 1.0), base(&mut s, 0.5, inside_y), "bottom edge");
}

#[test]
fn copy_and_paste_carries_the_conversion_to_another_frame() {
    let mut s = Session::with_demo();
    s.execute("develop.negative", &json!({"preset": "Gold 200"})).unwrap();
    let first = negative(&s);
    s.execute("develop.copy", &json!({"groups": ["negative"]})).unwrap();
    let ids: Vec<u64> = s.visible_cloned().iter().map(|p| p.0).collect();
    s.execute("library.select", &json!({"ids": [ids[1]], "active": ids[1]})).unwrap();
    assert!(!negative(&s).enabled);
    s.execute("develop.paste", &json!({})).unwrap();
    assert_eq!(negative(&s), first, "the roll converts with the first frame's measurement");
}

#[test]
fn booleans_must_be_booleans_and_atomic_on_error() {
    let mut s = Session::with_demo();
    for p in [json!({"on": "false"}), json!({"advanced": 1}), json!({"measure": "yes"}), json!({"clearBase": 0}), json!({"clearGray": "x"})] {
        assert!(s.execute("develop.negative", &p).is_err(), "{p}");
    }
    // a valid preset next to an invalid tone changes nothing
    assert!(s.execute("develop.negative", &json!({"preset": "Gold 200", "tone": "spicy"})).is_err());
    assert_eq!(negative(&s), lightcraft_develop::Negative::default());
    for p in [json!({"x": 0.5, "y": 0.5, "target": 123}), json!({"x": 0.5, "y": 0.5, "target": 7})] {
        assert!(s.execute("develop.negativePick", &p).is_err(), "{p}");
    }
    assert_eq!(negative(&s), lightcraft_develop::Negative::default());
}

#[test]
fn off_changes_the_choices_and_can_still_measure() {
    let mut s = Session::with_demo();
    s.execute("develop.negative", &json!({"on": false, "preset": "Gold 200"})).unwrap();
    let n = negative(&s);
    assert!(!n.enabled && n.measured.is_none());
    assert_eq!(n.preset, "Gold 200");
    let r = s.execute("develop.negative", &json!({"on": false, "measure": true, "border": 20})).unwrap();
    assert!(!negative(&s).enabled && negative(&s).measured.is_some());
    assert_eq!(r["border"], json!(20.0));
}

#[test]
fn the_border_is_validated_and_changes_the_measurement() {
    let mut s = Session::with_demo();
    for b in [json!(-1), json!(46), json!("8")] {
        assert!(s.execute("develop.negative", &json!({"border": b})).is_err(), "{b}");
    }
    s.execute("develop.negative", &json!({"border": 0})).unwrap();
    let none = negative(&s).measured.unwrap();
    s.execute("develop.negative", &json!({"measure": true, "border": 40})).unwrap();
    let wide = negative(&s).measured.unwrap();
    assert_ne!(none, wide, "a different border measures a different area");
    s.execute("develop.negative", &json!({"measure": true, "border": 45})).unwrap();
}

#[test]
fn the_measurement_is_taken_inside_the_crop_and_orientation() {
    let mut s = Session::with_demo();
    s.execute("develop.negative", &json!({"on": false, "measure": true})).unwrap();
    let whole = negative(&s).measured.unwrap();
    s.execute("crop.set", &json!({"rect": [0.5, 0.5, 1.0, 1.0]})).unwrap();
    s.execute("develop.negative", &json!({"on": false, "measure": true})).unwrap();
    let cropped = negative(&s).measured.unwrap();
    assert_ne!(whole, cropped, "the measurement follows the crop");
    assert!(cropped.base.iter().chain(&cropped.black).chain(&cropped.white).all(|v| v.is_finite()));
    // the crop is in the oriented photo: the same box after a turn covers other pixels of the scan (a turn turns the
    // crop with the photo, so the box is set again)
    s.execute("photo.rotateRight", &json!({})).unwrap();
    s.execute("crop.set", &json!({"rect": [0.5, 0.5, 1.0, 1.0]})).unwrap();
    s.execute("develop.negative", &json!({"on": false, "measure": true})).unwrap();
    let turned = negative(&s).measured.unwrap();
    assert_ne!(cropped, turned, "the measurement follows the orientation");
}

#[test]
fn a_second_pick_keeps_the_measurement_and_each_pick_is_one_undo_step() {
    let mut s = Session::with_demo();
    s.execute("develop.negativePick", &json!({"x": 0.01, "y": 0.01})).unwrap();
    let m = negative(&s).measured;
    s.execute("develop.negativePick", &json!({"x": 0.5, "y": 0.5, "target": "gray"})).unwrap();
    assert_eq!(negative(&s).measured, m);
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(negative(&s).gray.is_none() && negative(&s).base.is_some());
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(!negative(&s).enabled);
}

#[test]
fn without_a_photo_the_commands_fail_and_change_nothing() {
    let mut s = Session::new();
    assert!(s.execute("develop.negative", &json!({})).is_err());
    assert!(s.execute("develop.negativePick", &json!({"x": 0.5, "y": 0.5})).is_err());
}

#[test]
fn the_default_copy_carries_the_conversion_and_its_measurement() {
    let mut s = Session::with_demo();
    s.execute("develop.negativePick", &json!({"x": 0.01, "y": 0.01})).unwrap();
    s.execute("develop.negative", &json!({"preset": "Gold 200"})).unwrap();
    s.execute("develop.copy", &json!({})).unwrap();
    let ids: Vec<u64> = s.visible_cloned().iter().map(|p| p.0).collect();
    s.execute("library.select", &json!({"ids": [ids[1]], "active": ids[1]})).unwrap();
    s.execute("develop.paste", &json!({})).unwrap();
    let n = negative(&s);
    assert!(n.enabled && n.preset == "Gold 200");
    assert!(n.base.is_some() && n.measured.is_some(), "the roll converts with the first frame's measurement: {n:?}");
}

/// The automatic adjustments read the positive: a converted negative gives other answers than the
/// same pixels left as they are.
#[test]
fn the_auto_commands_read_the_positive() {
    let run = |on: bool| {
        let mut s = Session::with_demo();
        if on {
            s.execute("develop.negative", &json!({})).unwrap();
        }
        let wb = s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
        let pick = s.execute("develop.wbPick", &json!({"x": 0.5, "y": 0.5})).unwrap();
        s.execute("develop.autoBwMix", &json!({})).unwrap();
        let bw = s.develop_of(s.active().unwrap()).unwrap().bw_mix;
        s.execute("develop.auto", &json!({})).unwrap();
        let d = s.develop_of(s.active().unwrap()).unwrap();
        (wb, pick, format!("{bw:?}"), format!("{:?}", d.light))
    };
    let (raw, positive) = (run(false), run(true));
    assert_ne!(raw.0, positive.0, "auto white balance");
    assert_ne!(raw.1, positive.1, "white balance selector");
    assert_ne!(raw.2, positive.2, "auto B&W mix");
    assert_ne!(raw.3, positive.3, "auto");
}

/// The Channel Mixer Neutral picker reads the positive: the same spot gives another mixer on a
/// converted negative than on the scan left as it is.
#[test]
fn the_mixer_neutral_pick_reads_the_positive() {
    let run = |on: bool| {
        let mut s = Session::with_demo();
        // a scan with a color cast, so its positive and the scan differ in more than brightness
        let id = s.active().unwrap();
        super::autosync_wb::raw_as_shot(&mut s, id, 5200.0, 0.0, false, 1.3);
        if on {
            s.execute("develop.negative", &json!({})).unwrap();
        }
        s.execute("develop.mixerNeutralPick", &json!({"x": 0.5, "y": 0.5})).unwrap()["mixer"].clone()
    };
    assert_ne!(run(false), run(true));
}

/// Auto Sync's Auto white balance is worked out on each photo's positive: a negative beside it gets
/// what `develop.wb` Auto gives it alone.
#[test]
fn auto_sync_white_balance_reads_each_photos_positive() {
    use super::autosync_wb::three_raws;
    let (mut s, [a, b, _]) = three_raws();
    let wb = |s: &Session| {
        let d = s.develop_of(b).unwrap();
        (d.wb.temp, d.wb.tint)
    };
    // what Auto gives the converted negative on its own
    s.execute("library.select", &json!({"ids": [b.0], "active": b.0})).unwrap();
    s.execute("develop.negative", &json!({})).unwrap();
    s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
    let alone = wb(&s);
    s.execute("develop.wb", &json!({"mode": "asShot"})).unwrap();
    assert_ne!(wb(&s), alone);
    // the same photo reached through the active photo's switch to Auto
    s.execute("library.select", &json!({"ids": [a.0, b.0], "active": a.0})).unwrap();
    s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
    assert_eq!(wb(&s), alone);
}

/// A recipe that resets a Convert Negative slider to its default is a recipe, as for any slider
/// (the conversion is left out of stored settings at its defaults).
#[test]
fn a_recipe_can_reset_a_negative_slider() {
    let mut s = Session::with_demo();
    let r = s.execute("preset.saveRecipe", &json!({"name": "Neg reset", "recipe": [{"id": "negative.exposure", "value": 0}]}));
    let id = r.expect("saved")["id"].as_str().unwrap().to_string();
    let p = s.presets.iter().find(|p| p.id == id).unwrap();
    assert_eq!(p.settings, json!({"negative": {"exposure": 0.0}}));
}

#[test]
fn switching_on_turns_the_section_eye_back_on() {
    let mut s = Session::with_demo();
    let eye = |s: &Session| s.develop_of(s.active().unwrap()).unwrap().section_enabled("negative");
    s.execute("develop.sectionEnabled", &json!({"section": "negative", "enabled": false})).unwrap();
    assert!(!eye(&s));
    s.execute("develop.negative", &json!({"on": false})).unwrap();
    assert!(!eye(&s), "off leaves the section as it is");
    s.execute("develop.negative", &json!({})).unwrap();
    assert!(eye(&s) && negative(&s).enabled);
    s.execute("develop.sectionEnabled", &json!({"section": "negative", "enabled": false})).unwrap();
    s.execute("develop.negativePick", &json!({"x": 0.01, "y": 0.01})).unwrap();
    assert!(eye(&s), "a pick switches the conversion on and shows it");
}

/// An edit that switches the conversion off and Auto on reads each photo's own (unconverted)
/// pixels, as Auto alone does with the conversion off.
#[test]
fn auto_sync_white_balance_follows_a_conversion_switched_off() {
    use super::autosync_wb::three_raws;
    let (mut s, [a, b, _]) = three_raws();
    let wb = |s: &Session| {
        let d = s.develop_of(b).unwrap();
        (d.wb.temp, d.wb.tint)
    };
    // what Auto gives the photo with the conversion off
    s.execute("library.select", &json!({"ids": [b.0], "active": b.0})).unwrap();
    s.execute("develop.negative", &json!({"on": false})).unwrap();
    s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
    let alone = wb(&s);
    // the same photo converted, with As Shot
    s.execute("develop.negative", &json!({})).unwrap();
    s.execute("develop.wb", &json!({"mode": "asShot"})).unwrap();
    assert_ne!(wb(&s), alone);
    s.execute("library.select", &json!({"ids": [a.0], "active": a.0})).unwrap();
    s.execute("develop.negative", &json!({})).unwrap();
    s.execute("library.select", &json!({"ids": [a.0, b.0], "active": a.0})).unwrap();
    s.execute("develop.merge", &json!({"settings": {"negative": {"enabled": false}, "wb": {"mode": "auto"}}})).unwrap();
    assert!(!s.develop_of(b).unwrap().negative.enabled);
    assert_eq!(wb(&s), alone);
}

/// Auto Sync switching the conversion on carries the active photo's measurement to the other selected photos, though
/// no measurement leaf of the edit changed; an active photo without one leaves them their own.
#[test]
fn auto_sync_switching_on_carries_the_active_measurement() {
    use super::autosync_wb::three_raws;
    let (mut s, [a, b, c]) = three_raws();
    let of = |s: &Session, id: lightcraft_catalog::PhotoId| s.develop_of(id).unwrap().negative.clone();
    s.execute("library.select", &json!({"ids": [b.0], "active": b.0})).unwrap();
    s.execute("develop.negative", &json!({"on": false, "measure": true})).unwrap();
    let own = of(&s, b).measured;
    assert!(own.is_some());
    s.execute("library.select", &json!({"ids": [a.0, b.0], "active": a.0})).unwrap();
    s.execute("develop.merge", &json!({"settings": {"negative": {"enabled": true}}})).unwrap();
    assert!(of(&s, b).enabled);
    assert_eq!(of(&s, b).measured, own, "the active photo has none to send");
    s.execute("library.select", &json!({"ids": [a.0], "active": a.0})).unwrap();
    s.execute("develop.negative", &json!({"measure": true})).unwrap();
    s.execute("develop.negative", &json!({"on": false})).unwrap();
    let active = of(&s, a).measured;
    assert!(active.is_some());
    s.execute("library.select", &json!({"ids": [a.0, b.0, c.0], "active": a.0})).unwrap();
    s.execute("develop.negative", &json!({})).unwrap();
    for id in [b, c] {
        assert!(of(&s, id).enabled, "photo {}", id.0);
        assert_eq!(of(&s, id).measured, active, "photo {}", id.0);
    }
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(!of(&s, c).enabled);
}

/// The section eye is a way to switch the conversion on: the targets get the active photo's
/// measurement then too, though no `negative` leaf changed.
#[test]
fn auto_sync_section_eye_on_carries_the_active_measurement() {
    use super::autosync_wb::three_raws;
    let (mut s, [a, b, _]) = three_raws();
    let of = |s: &Session, id: lightcraft_catalog::PhotoId| s.develop_of(id).unwrap().negative.clone();
    // each photo alone: converting, measured on its own scan, the section eye off
    for (id, border) in [(a, 5.0), (b, 20.0)] {
        s.execute("library.select", &json!({"ids": [id.0], "active": id.0})).unwrap();
        s.execute("develop.negative", &json!({"border": border})).unwrap();
        s.execute("develop.sectionEnabled", &json!({"section": "negative", "enabled": false})).unwrap();
    }
    let active = of(&s, a).measured;
    assert!(active.is_some() && of(&s, b).measured != active);
    s.execute("library.select", &json!({"ids": [a.0, b.0], "active": a.0})).unwrap();
    s.execute("develop.negative", &json!({})).unwrap();
    assert!(lightcraft_pipeline::negative::enabled(&s.develop_of(b).unwrap()));
    assert_eq!(of(&s, b).measured, active);
}

/// An Auto white balance is worked out again when the conversion commands change the positive, in
/// the same undo step.
#[test]
fn auto_white_balance_follows_the_conversion() {
    let mut s = Session::with_demo();
    let wb = |s: &Session| {
        let d = s.develop_of(s.active().unwrap()).unwrap();
        (d.wb.temp, d.wb.tint)
    };
    // As Shot stays as it is
    s.execute("develop.negative", &json!({"on": false, "measure": true})).unwrap();
    let as_shot = wb(&s);
    s.execute("develop.negative", &json!({})).unwrap();
    assert_eq!(wb(&s), as_shot);
    s.execute("develop.negative", &json!({"on": false})).unwrap();
    s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
    let scan = wb(&s);
    s.execute("develop.negative", &json!({})).unwrap();
    let converted = wb(&s);
    assert_ne!(converted, scan);
    s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
    assert_eq!(wb(&s), converted);
    // the repeated Auto, then the conversion with its white balance
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(wb(&s), scan);
    assert!(!negative(&s).enabled);
    s.execute("develop.negativePick", &json!({"x": 0.01, "y": 0.01})).unwrap();
    let picked = wb(&s);
    s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
    assert_eq!(wb(&s), picked);
}

/// The photos Auto Sync carries an Auto white balance to get it worked out again on their own
/// positive when the conversion goes on.
#[test]
fn auto_sync_auto_white_balance_follows_the_conversion() {
    use super::autosync_wb::{close, raw_as_shot, three_raws};
    let (mut s, [a, b, _]) = three_raws();
    // a cast on the active photo too, so its own Auto moves with the conversion
    raw_as_shot(&mut s, a, 5200.0, 4.0, false, 1.2);
    let wb = |s: &Session| {
        let d = s.develop_of(b).unwrap();
        (d.wb.temp, d.wb.tint)
    };
    s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
    s.execute("develop.negative", &json!({})).unwrap();
    let synced = wb(&s);
    s.execute("library.select", &json!({"ids": [b.0], "active": b.0})).unwrap();
    s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
    assert!(close(wb(&s), synced), "{:?}, synced {synced:?}", wb(&s));
}

/// Turning the section eye on changes B's positive (A's measurement goes to B), so B's Auto white
/// balance is worked out again, though A's white balance is the same; an As Shot one stays.
#[test]
fn auto_sync_auto_white_balance_follows_the_section_eye() {
    use super::autosync_wb::{close, three_raws};
    for auto in [true, false] {
        let (mut s, [a, b, _]) = three_raws();
        let wb = |s: &Session| {
            let d = s.develop_of(b).unwrap();
            (d.wb.temp, d.wb.tint)
        };
        // A converting with its section eye off, B converting with another measurement
        for (id, border) in [(b, 20.0), (a, 5.0)] {
            s.execute("library.select", &json!({"ids": [id.0], "active": id.0})).unwrap();
            s.execute("develop.negative", &json!({"border": border})).unwrap();
        }
        s.execute("develop.sectionEnabled", &json!({"section": "negative", "enabled": false})).unwrap();
        s.execute("library.select", &json!({"ids": [b.0], "active": b.0})).unwrap();
        s.execute("develop.wb", &json!({"mode": if auto { "auto" } else { "asShot" }})).unwrap();
        let before = wb(&s);
        s.execute("library.select", &json!({"ids": [a.0, b.0], "active": a.0})).unwrap();
        s.execute("develop.sectionEnabled", &json!({"section": "negative", "enabled": true})).unwrap();
        assert_eq!(s.develop_of(b).unwrap().negative.measured, s.develop_of(a).unwrap().negative.measured);
        let synced = wb(&s);
        if auto {
            s.execute("library.select", &json!({"ids": [b.0], "active": b.0})).unwrap();
            s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
            assert!(close(synced, wb(&s)), "{synced:?} vs alone {:?}", wb(&s));
            assert!(!close(synced, before), "the conversion changed the Auto result");
        } else {
            assert_eq!(synced, before);
        }
    }
}

#[test]
fn a_stated_border_measures_again() {
    let mut s = Session::with_demo();
    s.execute("develop.negative", &json!({"border": 0})).unwrap();
    let none = negative(&s).measured;
    assert!(none.is_some());
    let r = s.execute("develop.negative", &json!({"border": 40})).unwrap();
    assert_ne!(negative(&s).measured, none);
    assert_eq!(r["border"], json!(40.0));
    s.execute("develop.negative", &json!({"on": false, "border": 0})).unwrap();
    assert!(!negative(&s).enabled);
    assert_eq!(negative(&s).measured, none);
    assert!(s.execute("develop.negative", &json!({"measure": false, "border": 10})).is_err());
    assert_eq!(negative(&s).measured, none);
}

/// Stating the border (the panel's Border slider on release) measures again in one undo step, and
/// undoing it brings back both the border and the measurement.
#[test]
fn the_border_slider_measures_again_in_one_undo_step() {
    let mut s = Session::with_demo();
    s.execute("develop.negative", &json!({})).unwrap();
    let before = negative(&s);
    assert_eq!(before.measure_border, 0.08);
    s.execute("develop.negative", &json!({"border": 30})).unwrap();
    let after = negative(&s);
    assert_eq!(after.measure_border, 0.3);
    assert_ne!(after.measured, before.measured);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(negative(&s), before);
}

/// The toning controls are develop controls, kept in range, and in Simple they change nothing the
/// conversion reads (Auto white balance is not worked out again), in Advanced they do.
#[test]
fn the_toning_controls_are_develop_controls_that_only_advanced_reads() {
    let mut s = Session::with_demo();
    s.execute("develop.negative", &json!({"advanced": false})).unwrap();
    for (id, v, stored) in [
        ("negative.separation", 99.0, 50.0),
        ("negative.highlightHue", 400.0, 40.0),
        ("negative.shadowHue", -30.0, 330.0),
        ("negative.highlightAmount", 40.0, 40.0),
        ("negative.highlightReach", 80.0, 80.0),
        ("negative.shadowHue", 210.0, 210.0),
        ("negative.shadowAmount", 30.0, 30.0),
        ("negative.shadowReach", -5.0, 0.0),
        ("negative.midHue", 90.0, 90.0),
        ("negative.midAmount", 20.0, 20.0),
        ("negative.highlightRolloff", 50.0, 50.0),
        ("negative.shadowRolloff", 60.0, 60.0),
    ] {
        s.execute("develop.set", &json!({"control": id, "value": v})).unwrap();
        let got = lightcraft_develop::controls::get(&s.develop_of(s.active().unwrap()).unwrap(), id);
        assert_eq!(got, Some(stored), "{id}");
    }
    let simple = crate::cmd::converts_alike;
    let d = s.develop_of(s.active().unwrap()).unwrap();
    let mut plain = (*d).clone();
    plain.negative = lightcraft_develop::Negative { advanced: false, ..lightcraft_develop::Negative::default() };
    plain.negative.enabled = true;
    plain.negative.measured = d.negative.measured;
    let mut with = plain.clone();
    with.negative = lightcraft_develop::Negative { advanced: false, ..d.negative.clone() };
    assert!(simple(&plain, &with), "Simple ignores them");
    with.negative.advanced = true;
    assert!(!simple(&plain, &with), "Advanced reads them");
    // at their defaults Advanced converts as Simple does
    let mut defaults = plain.clone();
    defaults.negative.advanced = true;
    assert!(simple(&plain, &defaults));
}

/// An Auto white balance is worked out again by every edit that changes the conversion, whatever
/// command makes it, and the refreshed value is in the edit's own undo step.
mod auto_wb_follows {
    use serde_json::json;

    use super::super::autosync_wb::{close, raw_as_shot};
    use crate::Session;

    fn wb(s: &Session) -> (f64, f64) {
        let d = s.develop_of(s.active().unwrap()).unwrap();
        (d.wb.temp, d.wb.tint)
    }

    /// A photo with a colour cast on a decoded raw source, converted, white balance As Shot.
    fn converted() -> Session {
        let mut s = Session::with_demo();
        let id = s.active().unwrap();
        raw_as_shot(&mut s, id, 5200.0, 4.0, false, 1.3);
        s.execute("develop.negative", &json!({})).unwrap();
        s
    }

    /// The conversion switched off and the white balance `mode`.
    fn scan(mut s: Session, mode: &str) -> Session {
        s.execute("develop.negative", &json!({"on": false})).unwrap();
        s.execute("develop.wb", &json!({"mode": mode})).unwrap();
        s
    }

    /// A scan (white balance `mode`) with a conversion kept in a preset and on the clipboard.
    fn scan_with_saved_look(mode: &str) -> Session {
        let mut s = converted();
        s.execute("develop.set", &json!({"control": "negative.temp", "value": -40})).unwrap();
        s.execute("preset.create", &json!({"name": "Cold roll", "groups": ["negative"]})).unwrap();
        s.execute("develop.copy", &json!({"groups": ["negative"]})).unwrap();
        scan(s, mode)
    }

    /// A photo on Auto whose file is missing: nothing to decode, so a refresh that tries to read it fails.
    pub(super) fn unreadable_auto() -> (Session, lightcraft_catalog::PhotoId) {
        use lightcraft_catalog::{Op, Photo, PhotoId, Source};
        let mut s = Session::new();
        let id = PhotoId(1);
        let p = Photo::new(
            id,
            Source::File { path: "/lightcraft-no-such-dir/IMG_001.jpg".into() },
            "IMG_001.jpg",
            "JPEG",
            600,
            400,
            "2026-01-01T00:00:00",
        );
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        let mut d = (*s.develop_of(id).unwrap()).clone();
        d.wb.mode = lightcraft_develop::WbMode::Auto;
        d.wb.temp = 5500.0;
        d.wb.tint = 3.0;
        s.catalog.apply(Op::SetDevelop { id, settings: std::sync::Arc::new(d), label: "x".into(), edited: None }).unwrap();
        s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
        (s, id)
    }

    /// The balance choice alone does not change the positive: the measurement it made does. Stored
    /// without a measurement, a change of it leaves Auto alone (the photo is unreadable, so a
    /// refresh attempt would be named).
    #[test]
    fn the_balance_choice_alone_leaves_auto_alone() {
        let (mut s, _) = unreadable_auto();
        let merge = |s: &mut Session, n: serde_json::Value| s.execute("develop.merge", &json!({"settings": {"negative": n}})).unwrap();
        assert!(merge(&mut s, json!({"enabled": true})).get("autoWbKept").is_some(), "switching it on converts");
        let r = merge(&mut s, json!({"measure_neutral": false}));
        assert!(r.get("autoWbKept").is_none(), "{r}");
        let r = merge(
            &mut s,
            json!({"measured": {"base": [0.5, 0.4, 0.3], "black": [0.1, 0.1, 0.1], "white": [0.9, 0.9, 0.9], "balance": [1.0, 1.0, 1.0]}}),
        );
        assert!(r.get("autoWbKept").is_some(), "a measurement changes the positive: {r}");
    }

    /// In Simple the Advanced-only choices don't reach the positive: changing one doesn't work Auto out again (the
    /// photo is unreadable, so a refresh attempt would be named); in Advanced it does.
    #[test]
    fn an_advanced_only_choice_in_simple_leaves_auto_alone() {
        let (mut s, _) = unreadable_auto();
        let merge = |s: &mut Session, n: serde_json::Value| s.execute("develop.merge", &json!({"settings": {"negative": n}})).unwrap();
        assert!(merge(&mut s, json!({"enabled": true, "advanced": false})).get("autoWbKept").is_some(), "switching it on converts");
        let r = merge(&mut s, json!({"tone": "cinematic", "base": [0.5, 0.4, 0.3], "range": 5.0}));
        assert!(r.get("autoWbKept").is_none(), "{r}");
        let r = merge(&mut s, json!({"advanced": true}));
        assert!(r.get("autoWbKept").is_some(), "Advanced applies them: {r}");
        let r = merge(&mut s, json!({"tone": "linear"}));
        assert!(r.get("autoWbKept").is_some(), "{r}");
    }

    /// The Advanced flag alone gives the same positive, so toggling only it doesn't work Auto out again.
    #[test]
    fn toggling_only_the_advanced_flag_leaves_auto_alone() {
        let (mut s, id) = unreadable_auto();
        let before = s.develop_of(id).unwrap().wb;
        s.execute("develop.merge", &json!({"settings": {"negative": {"enabled": true}}})).unwrap();
        for advanced in [true, false] {
            let r = s.execute("develop.merge", &json!({"settings": {"negative": {"advanced": advanced}}})).unwrap();
            assert!(r.get("autoWbKept").is_none(), "{advanced}: {r}");
            assert_eq!(s.develop_of(id).unwrap().wb, before);
        }
    }

    /// When the pixels don't load, the edit commits with the white balance the photo had (as the result says),
    /// not the Auto values the edit brought (History steps included).
    #[test]
    fn a_failed_refresh_commits_the_white_balance_it_kept() {
        let (mut s, id) = unreadable_auto();
        let before = s.develop_of(id).unwrap().wb;
        let r = s
            .execute("develop.merge", &json!({"settings": {"negative": {"enabled": true}, "wb": {"mode": "auto", "temp": 7000.0, "tint": 20.0}}}))
            .unwrap();
        assert_eq!(r["autoWbKept"], json!([id.0]), "{r}");
        let d = s.develop_of(id).unwrap();
        assert!(d.negative.enabled);
        assert_eq!(d.wb, before);
        assert!(s.catalog.photo(id).unwrap().history.iter().all(|h| h.settings.wb == before), "the History steps carry it too");
    }

    /// A photo on Custom that is asked for Auto while its pixels don't load keeps its Custom white balance.
    #[test]
    fn a_failed_refresh_keeps_a_custom_white_balance() {
        let (mut s, id) = unreadable_auto();
        s.execute("develop.wb", &json!({"mode": "custom", "temp": 4300.0, "tint": -7.0})).unwrap();
        let before = s.develop_of(id).unwrap().wb;
        assert_eq!(before.mode, lightcraft_develop::WbMode::Custom);
        let r = s
            .execute("develop.merge", &json!({"settings": {"negative": {"enabled": true}, "wb": {"mode": "auto", "temp": 7000.0, "tint": 20.0}}}))
            .unwrap();
        assert_eq!(r["autoWbKept"], json!([id.0]), "{r}");
        assert_eq!(s.develop_of(id).unwrap().wb, before);
        assert!(s.catalog.photo(id).unwrap().history.iter().all(|h| h.settings.wb.temp != 7000.0), "no History step carries the refused Auto");
    }

    /// Runs `change`: the stored white balance is then what Auto gives on the new positive, it
    /// moved, and one undo gives the previous one back.
    fn follows(mut s: Session, change: impl FnOnce(&mut Session)) {
        let before = wb(&s);
        let undo = s.undo.len();
        change(&mut s);
        let stored = wb(&s);
        assert_eq!(s.undo.len(), undo + 1, "one undo step");
        assert!(!close(stored, before), "{stored:?} moved from {before:?}");
        s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
        assert!(close(stored, wb(&s)), "stored {stored:?}, Auto now {:?}", wb(&s));
        s.execute("edit.undo", &json!({})).unwrap();
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(wb(&s), before);
    }

    /// Runs `change` on a photo on As Shot: its white balance stays.
    fn stays(mut s: Session, change: impl FnOnce(&mut Session)) {
        let before = s.develop_of(s.active().unwrap()).unwrap().wb;
        change(&mut s);
        assert_eq!(s.develop_of(s.active().unwrap()).unwrap().wb, before);
    }

    fn section(s: &mut Session, on: bool) {
        s.execute("develop.sectionEnabled", &json!({"section": "negative", "enabled": on})).unwrap();
    }

    #[test]
    fn the_section_eye() {
        let eye_off = |mode: &str| {
            let mut s = converted();
            section(&mut s, false);
            s.execute("develop.wb", &json!({"mode": mode})).unwrap();
            s
        };
        let eye_on = |mode: &str| {
            let mut s = converted();
            s.execute("develop.wb", &json!({"mode": mode})).unwrap();
            s
        };
        follows(eye_off("auto"), |s| section(s, true));
        follows(eye_on("auto"), |s| section(s, false));
        stays(eye_off("asShot"), |s| section(s, true));
        stays(eye_on("asShot"), |s| section(s, false));
    }

    #[test]
    fn a_conversion_slider() {
        let change = |s: &mut Session| {
            s.execute("develop.set", &json!({"control": "negative.temp", "value": 40})).unwrap();
        };
        follows(
            {
                let mut s = converted();
                s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
                s
            },
            change,
        );
        stays(converted(), change);
    }

    #[test]
    fn a_merge_with_a_conversion() {
        let change = |s: &mut Session| {
            s.execute("develop.merge", &json!({"settings": {"negative": {"enabled": true}}})).unwrap();
        };
        follows(scan(converted(), "auto"), change);
        stays(scan(converted(), "asShot"), change);
    }

    /// A merge's label says nothing about its white balance: one that starts like a restore's still works Auto out again.
    #[test]
    fn a_merge_labelled_like_a_restore() {
        let merge = |label: Option<&str>| {
            let mut s = scan(converted(), "auto");
            let mut args = json!({"settings": {"negative": {"enabled": true}}});
            if let Some(label) = label {
                args["label"] = json!(label);
            }
            s.execute("develop.merge", &args).unwrap();
            wb(&s)
        };
        let default = merge(None);
        assert_eq!(merge(Some("Restore film look")), default);
        assert_eq!(merge(Some("History: film look")), default);
    }

    #[test]
    fn a_preset_with_a_conversion() {
        let change = |s: &mut Session| {
            let id = s.presets.iter().find(|p| p.name == "Cold roll").unwrap().id.clone();
            s.execute("preset.apply", &json!({"id": id})).unwrap();
        };
        follows(scan_with_saved_look("auto"), change);
        stays(scan_with_saved_look("asShot"), change);
    }

    /// The preset panel's thumbnail and hover preview show the settings applying the preset commits, Auto white
    /// balance included; a preset that converts alike is not worked out and nothing is remembered for it.
    #[test]
    fn the_preset_preview_is_the_applied_preset() {
        let mut s = scan_with_saved_look("auto");
        let id = s.active().unwrap();
        let preset = s.presets.iter().find(|p| p.name == "Cold roll").unwrap().clone();
        let before = s.develop_of(id).unwrap();
        let shown = s.preset_applied(id, &preset, 1.0).unwrap();
        assert!(!close((shown.wb.temp, shown.wb.tint), (before.wb.temp, before.wb.tint)), "the preview has the Auto of its positive");
        assert_eq!(s.preset_applied(id, &preset, 1.0).unwrap(), shown);
        assert_eq!(s.auto_wb_memo.len(), 1, "worked out once");
        s.execute("preset.apply", &json!({"id": preset.id})).unwrap();
        assert_eq!(*s.develop_of(id).unwrap(), shown);
        // a preset that names nothing of the conversion
        s.auto_wb_memo.clear();
        let mut light = preset.clone();
        light.settings = json!({"light": {"exposure": 1.0}});
        s.preset_applied(id, &light, 1.0).unwrap();
        assert!(s.auto_wb_memo.is_empty());
    }

    /// The remembered previews are dropped when the catalog changes without a commit of the photo (a source re-read
    /// forgets decoded media through a system op): the preview works Auto out on the pixels now there.
    #[test]
    fn a_preview_is_worked_out_again_after_a_source_change() {
        let mut s = scan_with_saved_look("auto");
        let id = s.active().unwrap();
        let preset = s.presets.iter().find(|p| p.name == "Cold roll").unwrap().clone();
        let shown = s.preset_applied(id, &preset, 1.0).unwrap();
        raw_as_shot(&mut s, id, 5200.0, 4.0, false, 0.7);
        assert_eq!(s.preset_applied(id, &preset, 1.0).unwrap(), shown, "remembered while nothing changed");
        s.apply_system(lightcraft_catalog::Op::SetAsShotWb { id, wb: Some((5200.0, 4.0)) }).unwrap();
        let again = s.preset_applied(id, &preset, 1.0).unwrap();
        assert!(!close((again.wb.temp, again.wb.tint), (shown.wb.temp, shown.wb.tint)), "{:?} vs {:?}", again.wb, shown.wb);
    }

    /// A preview of a photo whose pixels don't load keeps its white balance and is tried once, until the catalog changes.
    #[test]
    fn a_failed_preview_is_tried_once() {
        let (mut s, id) = unreadable_auto();
        let mut preset = s.presets[0].clone();
        preset.settings = json!({"negative": {"enabled": true}});
        let before = s.develop_of(id).unwrap().wb;
        assert_eq!(s.preset_applied(id, &preset, 1.0).unwrap().wb, before);
        assert_eq!(s.auto_wb_memo.len(), 1, "the failure is remembered");
        // the pixels become readable: the remembered answer stands until something changes
        raw_as_shot(&mut s, id, 5200.0, 4.0, false, 1.3);
        assert_eq!(s.preset_applied(id, &preset, 1.0).unwrap().wb, before);
        s.apply_system(lightcraft_catalog::Op::SetAsShotWb { id, wb: Some((5200.0, 4.0)) }).unwrap();
        assert_ne!(s.preset_applied(id, &preset, 1.0).unwrap().wb, before, "tried again after a change");
    }

    /// A failed preview is tried again once it is old enough: a file that comes back without a catalog change shows
    /// its Auto after a few seconds.
    #[test]
    fn a_failed_preview_is_tried_again_when_it_is_old() {
        let (mut s, id) = unreadable_auto();
        let mut preset = s.presets[0].clone();
        preset.settings = json!({"negative": {"enabled": true}});
        let before = s.develop_of(id).unwrap().wb;
        assert_eq!(s.preset_applied(id, &preset, 1.0).unwrap().wb, before);
        // a catalog change would drop the memo: only the age may bring the retry
        raw_as_shot(&mut s, id, 5200.0, 4.0, false, 1.3);
        assert_eq!(s.preset_applied(id, &preset, 1.0).unwrap().wb, before, "not again at once");
        let old = web_time::Instant::now().checked_sub(crate::presets::AUTO_WB_RETRY * 2).expect("an instant in the past");
        s.auto_wb_memo[0].3 = Some(old);
        assert_ne!(s.preset_applied(id, &preset, 1.0).unwrap().wb, before, "tried again when old");
        assert!(s.auto_wb_memo.iter().all(|m| m.3.is_none()), "the new answer is a success");
    }

    #[test]
    fn a_paste() {
        let change = |s: &mut Session| {
            s.execute("develop.paste", &json!({})).unwrap();
        };
        follows(scan_with_saved_look("auto"), change);
        stays(scan_with_saved_look("asShot"), change);
    }

    #[test]
    fn an_unrelated_edit_leaves_it() {
        for convert in [false, true] {
            let mut s = converted();
            if !convert {
                s = scan(s, "auto");
            } else {
                s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
            }
            let before = wb(&s);
            s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
            assert_eq!(wb(&s), before);
        }
    }

    #[test]
    fn a_slider_drag_ends_in_one_step_with_the_white_balance() {
        let mut s = converted();
        s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
        let before = wb(&s);
        let undo = s.undo.len();
        s.begin_interaction("Temp").unwrap();
        for v in [10.0, 25.0, 40.0] {
            s.execute("develop.set", &json!({"control": "negative.temp", "value": v})).unwrap();
            // the preview already shows the Auto white balance of the positive it draws
            let shown = wb(&s);
            assert!(!close(shown, before), "{shown:?} vs {before:?}");
        }
        s.end_interaction().unwrap();
        assert_eq!(s.undo.len(), undo + 1);
        let stored = wb(&s);
        assert!(!close(stored, before));
        s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
        assert!(close(stored, wb(&s)));
        s.execute("edit.undo", &json!({})).unwrap();
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(wb(&s), before);
    }

    /// A version restored during a drag is its own step with its stored Auto white balance, not a preview the
    /// drag's end works Auto out over.
    #[test]
    fn a_version_restored_during_a_drag_keeps_its_white_balance() {
        let mut s = converted();
        s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
        s.execute("develop.set", &json!({"control": "negative.temp", "value": 40})).unwrap();
        s.execute("version.create", &json!({"name": "Cold"})).unwrap();
        // the version stores an Auto the photo's pixels would not give
        let id = s.active().unwrap();
        let mut versions = s.catalog.photo(id).unwrap().versions.clone();
        let mut stored = (*versions[0].settings).clone();
        (stored.wb.temp, stored.wb.tint) = (4321.0, 7.0);
        versions[0].settings = std::sync::Arc::new(stored);
        s.commit("Edit Version", lightcraft_catalog::Op::SetVersions { id, versions }).unwrap();
        s.execute("develop.set", &json!({"control": "negative.temp", "value": -30})).unwrap();
        s.begin_interaction("Temp").unwrap();
        s.execute("develop.set", &json!({"control": "negative.temp", "value": 10})).unwrap();
        s.execute("version.restore", &json!({"index": 0})).unwrap();
        s.end_interaction().unwrap();
        let d = s.develop_of(id).unwrap();
        assert_eq!(d.negative.temp, 40.0);
        assert_eq!((d.wb.temp, d.wb.tint), (4321.0, 7.0));
    }

    #[test]
    fn a_drag_back_to_the_start_restores_its_white_balance() {
        let mut s = converted();
        s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
        let before = wb(&s);
        let undo = s.undo.len();
        s.begin_interaction("Temp").unwrap();
        s.execute("develop.set", &json!({"control": "negative.temp", "value": 40})).unwrap();
        let away = wb(&s);
        assert!(!close(away, before), "{away:?} vs {before:?}");
        s.execute("develop.set", &json!({"control": "negative.temp", "value": 0})).unwrap();
        assert!(close(wb(&s), before), "preview back at the start: {:?} vs {before:?}", wb(&s));
        s.end_interaction().unwrap();
        assert!(close(wb(&s), before), "committed {:?} vs {before:?}", wb(&s));
        assert!(s.undo.len() <= undo + 1);
    }

    /// A redo while a drag is open is where the drag comes back to: its end does not put back the white
    /// balance from before the redo.
    #[test]
    fn a_redo_in_a_drag_keeps_the_redone_white_balance() {
        let mut s = converted();
        s.execute("develop.wb", &json!({"mode": "custom", "temp": 4300.0, "tint": -7.0})).unwrap();
        s.execute("develop.wb", &json!({"mode": "custom", "temp": 5100.0, "tint": 3.0})).unwrap();
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(wb(&s), (4300.0, -7.0));
        s.begin_interaction("Exposure").unwrap();
        s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5})).unwrap();
        s.execute("edit.redo", &json!({})).unwrap();
        s.end_interaction().unwrap();
        assert_eq!(wb(&s), (5100.0, 3.0));
    }

    /// Dragging a conversion slider on an Auto photo leaves the other selected photos' white balance
    /// modes alone (as a typed value does), and the dragged photo ends where a typed value puts it.
    #[test]
    fn a_drag_with_auto_sync_leaves_the_other_photos_white_balance_mode() {
        use super::super::autosync_wb::three_raws;
        let setup = |b_mode: &str| {
            let (mut s, [a, b, _]) = three_raws();
            raw_as_shot(&mut s, a, 5200.0, 4.0, false, 1.2);
            s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
            s.execute("develop.negative", &json!({})).unwrap();
            s.execute("library.select", &json!({"ids": [b.0], "active": b.0})).unwrap();
            if b_mode == "custom" {
                s.execute("develop.wb", &json!({"mode": "custom", "temp": 4000.0, "tint": 0.0})).unwrap();
            } else {
                s.execute("develop.wb", &json!({"mode": b_mode})).unwrap();
            }
            s.execute("library.select", &json!({"ids": [a.0, b.0], "active": a.0})).unwrap();
            (s, a, b)
        };
        for b_mode in ["custom", "asShot"] {
            let (mut direct, a, b) = setup(b_mode);
            direct.execute("develop.set", &json!({"control": "negative.temp", "value": 40})).unwrap();
            let (mut dragged, _, _) = setup(b_mode);
            let b_before = dragged.develop_of(b).unwrap().wb;
            dragged.execute("develop.beginInteraction", &json!({"label": "Temp"})).unwrap();
            for v in [10.0, 25.0, 40.0] {
                dragged.execute("develop.set", &json!({"control": "negative.temp", "value": v})).unwrap();
            }
            dragged.execute("develop.endInteraction", &json!({})).unwrap();
            let (db, kb) = (dragged.develop_of(b).unwrap(), direct.develop_of(b).unwrap());
            assert_eq!(db.wb, b_before, "{b_mode}: B keeps its white balance");
            assert_eq!(db.wb, kb.wb, "{b_mode}: B as after a typed value");
            assert_eq!(dragged.develop_of(a).unwrap().wb, direct.develop_of(a).unwrap().wb, "{b_mode}: A as after a typed value");
        }
    }

    /// The History step an edit pushes holds the settings the edit left, white balance included, so
    /// going back to it reproduces the edit.
    #[test]
    fn the_history_step_holds_the_refreshed_white_balance() {
        let mut s = scan(converted(), "auto");
        let id = s.active().unwrap();
        let scan_wb = wb(&s);
        s.execute("develop.negative", &json!({})).unwrap();
        let after = wb(&s);
        assert!(!close(after, scan_wb), "{after:?} vs {scan_wb:?}");
        let photo = s.catalog.photo(id).unwrap();
        let last = photo.history.len() - 1;
        let step = photo.history[last].settings.clone();
        assert_eq!(*step, *s.develop_of(id).unwrap());
        s.execute("history.restore", &json!({"index": last - 1})).unwrap();
        assert!(close(wb(&s), scan_wb));
        s.execute("history.restore", &json!({"index": last})).unwrap();
        assert!(close(wb(&s), after), "restored {:?} vs {after:?}", wb(&s));
    }

    /// A drag whose previews could not read the photo still asks for what its edits asked: at the end the pixels load
    /// and the Auto white balance is worked out, as the same merge does outside a drag.
    #[test]
    fn a_drag_that_could_not_read_works_auto_out_at_its_end() {
        let (mut s, id) = unreadable_auto();
        s.execute("develop.wb", &json!({"mode": "custom", "temp": 4300.0, "tint": -7.0})).unwrap();
        let custom = s.develop_of(id).unwrap().wb;
        s.execute("develop.beginInteraction", &json!({"label": "Convert"})).unwrap();
        s.execute("develop.merge", &json!({"settings": {"negative": {"enabled": true}, "wb": {"mode": "auto", "temp": 7000.0, "tint": 20.0}}}))
            .unwrap();
        assert_eq!(s.develop_of(id).unwrap().wb, custom, "the preview could not work Auto out");
        super::super::autosync_wb::raw_as_shot(&mut s, id, 5200.0, 4.0, false, 1.3);
        let r = s.execute("develop.endInteraction", &json!({})).unwrap();
        assert!(r.get("autoWbKept").is_none(), "{r}");
        let d = s.develop_of(id).unwrap();
        assert!(d.negative.enabled);
        assert_eq!(d.wb.mode, lightcraft_develop::WbMode::Auto);
        assert_ne!(d.wb, custom);
        assert_ne!((d.wb.temp, d.wb.tint), (7000.0, 20.0), "worked out on the pixels, not taken from the edit");
    }

    /// A History step restored during the drag brings its own white balance, which the end keeps: the Auto request
    /// no preview worked out was replaced by that commit.
    #[test]
    fn a_history_step_restored_in_a_drag_keeps_its_white_balance() {
        let (mut s, id) = unreadable_auto();
        let mut d = (*s.develop_of(id).unwrap()).clone();
        d.wb.temp = 6100.0;
        d.wb.tint = 9.0;
        let auto = d.wb;
        let settings = std::sync::Arc::new(d);
        let step = lightcraft_catalog::HistoryStep { label: "Auto step".into(), settings: settings.clone(), start: false, control: None };
        let ops = vec![
            lightcraft_catalog::Op::SetDevelop { id, settings, label: "Auto step".into(), edited: None },
            lightcraft_catalog::Op::PushHistory { id, step },
        ];
        s.commit_keeping_wb("Auto step", lightcraft_catalog::Op::Batch { ops }).unwrap();
        s.execute("develop.wb", &json!({"mode": "custom", "temp": 4300.0, "tint": -7.0})).unwrap();
        let step = s.catalog.photo(id).unwrap().history.iter().position(|h| h.settings.wb == auto).expect("a step with the Auto white balance");
        s.execute("develop.beginInteraction", &json!({"label": "Convert"})).unwrap();
        s.execute("develop.merge", &json!({"settings": {"negative": {"enabled": true}, "wb": {"mode": "auto", "temp": 7000.0, "tint": 20.0}}}))
            .unwrap();
        s.execute("history.restore", &json!({"index": step})).unwrap();
        let undo = s.undo.len();
        let r = s.execute("develop.endInteraction", &json!({})).unwrap();
        assert!(r.get("autoWbKept").is_none(), "{r}");
        assert_eq!(s.develop_of(id).unwrap().wb, auto, "the restored step's white balance");
        assert_eq!(s.undo.len(), undo, "the end adds no step");
    }

    /// An edit that names the white balance already shown still asks for it: restoring the drag's start white balance
    /// in a later step replaces the Auto an earlier step asked for, so the end adds no step.
    #[test]
    fn a_drag_keeps_the_white_balance_restored_explicitly_to_the_one_shown() {
        let (mut s, id) = unreadable_auto();
        s.execute("develop.wb", &json!({"mode": "custom", "temp": 4300.0, "tint": -7.0})).unwrap();
        let custom = s.develop_of(id).unwrap().wb;
        let undo = s.undo.len();
        s.execute("develop.beginInteraction", &json!({"label": "Convert"})).unwrap();
        s.execute("develop.merge", &json!({"settings": {"negative": {"enabled": true}, "wb": {"mode": "auto", "temp": 7000.0, "tint": 20.0}}}))
            .unwrap();
        assert_eq!(s.develop_of(id).unwrap().wb, custom, "the preview could not work Auto out");
        let wb = serde_json::to_value(custom).unwrap();
        s.execute("develop.merge", &json!({"settings": {"negative": {"enabled": false}, "wb": wb}})).unwrap();
        s.execute("develop.endInteraction", &json!({})).unwrap();
        let d = s.develop_of(id).unwrap();
        assert!(!d.negative.enabled);
        assert_eq!(d.wb, custom);
        assert_eq!(s.undo.len(), undo, "no step for a drag that came back");
    }

    /// A merge whose `wb` holds no white balance field changes none, so it doesn't replace the Auto the drag asked for
    /// with the Custom the preview shows.
    #[test]
    fn an_empty_wb_object_in_a_merge_does_not_name_a_white_balance() {
        let (mut s, id) = unreadable_auto();
        s.execute("develop.wb", &json!({"mode": "custom", "temp": 4300.0, "tint": -7.0})).unwrap();
        let custom = s.develop_of(id).unwrap().wb;
        s.execute("develop.beginInteraction", &json!({"label": "Convert"})).unwrap();
        s.execute("develop.merge", &json!({"settings": {"negative": {"enabled": true}, "wb": {"mode": "auto"}}})).unwrap();
        s.execute("develop.merge", &json!({"settings": {"negative": {"enabled": false}, "wb": {}}})).unwrap();
        super::super::autosync_wb::raw_as_shot(&mut s, id, 5200.0, 4.0, false, 1.3);
        s.execute("develop.endInteraction", &json!({})).unwrap();
        let d = s.develop_of(id).unwrap();
        assert_eq!(d.wb.mode, lightcraft_develop::WbMode::Auto, "the drag still asks for Auto");
        assert_ne!(d.wb, custom);
    }

    /// An Auto request no preview worked out is worked out at the end although the conversion is the start's again.
    fn unresolved_auto_drag(
        readable_at_the_end: bool,
    ) -> (Session, lightcraft_catalog::PhotoId, lightcraft_develop::WhiteBalance, serde_json::Value) {
        let (mut s, id) = unreadable_auto();
        s.execute("develop.wb", &json!({"mode": "custom", "temp": 4300.0, "tint": -7.0})).unwrap();
        let custom = s.develop_of(id).unwrap().wb;
        s.execute("develop.beginInteraction", &json!({"label": "Convert"})).unwrap();
        s.execute("develop.merge", &json!({"settings": {"negative": {"enabled": true}, "wb": {"mode": "auto", "temp": 7000.0, "tint": 20.0}}}))
            .unwrap();
        assert_eq!(s.develop_of(id).unwrap().wb, custom, "the preview could not work Auto out");
        s.execute("develop.merge", &json!({"settings": {"negative": {"enabled": false}, "wb": {}}})).unwrap();
        if readable_at_the_end {
            super::super::autosync_wb::raw_as_shot(&mut s, id, 5200.0, 4.0, false, 1.3);
        }
        let r = s.execute("develop.endInteraction", &json!({})).unwrap();
        (s, id, custom, r)
    }

    #[test]
    fn an_unresolved_auto_is_not_committed_unworked_when_the_photo_stays_unreadable() {
        let (s, id, custom, r) = unresolved_auto_drag(false);
        assert_eq!(r["autoWbKept"], json!([id.0]), "{r}");
        assert_eq!(s.develop_of(id).unwrap().wb, custom, "the start white balance stays");
    }

    #[test]
    fn an_unresolved_auto_is_worked_out_at_the_end_when_the_photo_reads() {
        let (s, id, custom, r) = unresolved_auto_drag(true);
        assert!(r.get("autoWbKept").is_none(), "{r}");
        let d = s.develop_of(id).unwrap();
        assert!(!d.negative.enabled);
        assert_eq!(d.wb.mode, lightcraft_develop::WbMode::Auto);
        assert_ne!(d.wb, custom);
        assert_ne!((d.wb.temp, d.wb.tint), (7000.0, 20.0), "worked out on the pixels, not taken from the edit");
    }

    /// A preview that fell back to the Custom white balance tries the pending Auto request again when it can read
    /// the photo, though the edit carries the Custom one shown.
    #[test]
    fn a_preview_tries_the_pending_auto_again_once_the_photo_reads() {
        let (mut s, id) = unreadable_auto();
        s.execute("develop.wb", &json!({"mode": "custom", "temp": 4300.0, "tint": -7.0})).unwrap();
        let custom = s.develop_of(id).unwrap().wb;
        s.execute("develop.beginInteraction", &json!({"label": "Convert"})).unwrap();
        s.execute("develop.merge", &json!({"settings": {"negative": {"enabled": true}, "wb": {"mode": "auto"}}})).unwrap();
        assert_eq!(s.develop_of(id).unwrap().wb, custom, "the preview could not work Auto out");
        s.execute("develop.set", &json!({"control": "negative.temp", "value": 10})).unwrap();
        assert_eq!(s.develop_of(id).unwrap().wb, custom, "still unreadable: the shown one stays");
        super::super::autosync_wb::raw_as_shot(&mut s, id, 5200.0, 4.0, false, 1.3);
        s.execute("develop.set", &json!({"control": "negative.temp", "value": 20})).unwrap();
        assert_eq!(s.develop_of(id).unwrap().wb, custom, "a failed read is not tried again at once");
        age_failed_auto_read(&mut s);
        s.execute("develop.set", &json!({"control": "negative.temp", "value": 40})).unwrap();
        let shown = s.develop_of(id).unwrap().wb;
        assert_eq!(shown.mode, lightcraft_develop::WbMode::Auto);
        assert_ne!(shown, custom, "worked out from the pixels now available");
    }

    /// The pending Auto is read once the photo loads, also by an edit that leaves the conversion alone: the preview
    /// shows the worked-out Auto, not the Custom white balance it fell back to.
    #[test]
    fn a_preview_that_leaves_the_conversion_alone_still_reads_the_pending_auto() {
        let (mut s, id) = unreadable_auto();
        s.execute("develop.wb", &json!({"mode": "custom", "temp": 4300.0, "tint": -7.0})).unwrap();
        let custom = s.develop_of(id).unwrap().wb;
        s.execute("develop.beginInteraction", &json!({"label": "Convert"})).unwrap();
        s.execute("develop.merge", &json!({"settings": {"negative": {"enabled": true}, "wb": {"mode": "auto"}}})).unwrap();
        assert_eq!(s.develop_of(id).unwrap().wb, custom, "the preview could not work Auto out");
        super::super::autosync_wb::raw_as_shot(&mut s, id, 5200.0, 4.0, false, 1.3);
        age_failed_auto_read(&mut s);
        s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5})).unwrap();
        let shown = s.develop_of(id).unwrap().wb;
        assert_eq!(shown.mode, lightcraft_develop::WbMode::Auto);
        assert_ne!(shown, custom, "worked out from the pixels now available");
    }

    /// The drag's failed read of the pending Auto is old enough to be tried again.
    fn age_failed_auto_read(s: &mut Session) {
        let old = web_time::Instant::now().checked_sub(crate::presets::AUTO_WB_RETRY * 2).expect("an instant in the past");
        s.interaction.as_mut().expect("a drag").auto_failed_at = Some(old);
    }

    /// A pending Auto that cannot be read is not read again on every later step of the drag: it is tried again once
    /// the failed read is old enough, and a step that leaves the conversion alone reads nothing else.
    #[test]
    fn a_failed_pending_auto_is_not_read_again_on_every_step() {
        let (mut s, id) = unreadable_auto();
        s.execute("develop.wb", &json!({"mode": "custom", "temp": 4300.0, "tint": -7.0})).unwrap();
        let custom = s.develop_of(id).unwrap().wb;
        let loads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = loads.clone();
        s.media.file_loader = Some(std::sync::Arc::new(move |_, _, _| {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err("gone".to_string())
        }));
        s.execute("develop.beginInteraction", &json!({"label": "Convert"})).unwrap();
        s.execute("develop.merge", &json!({"settings": {"negative": {"enabled": true}, "wb": {"mode": "auto"}}})).unwrap();
        let after_merge = loads.load(std::sync::atomic::Ordering::SeqCst);
        assert!(after_merge > 0, "the merge tried to read the photo");
        for step in 1..=5 {
            s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.1 * f64::from(step)})).unwrap();
        }
        assert_eq!(loads.load(std::sync::atomic::Ordering::SeqCst), after_merge, "the steps did not read the photo again");
        assert_eq!(s.develop_of(id).unwrap().wb, custom);
        age_failed_auto_read(&mut s);
        s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.7})).unwrap();
        assert!(loads.load(std::sync::atomic::Ordering::SeqCst) > after_merge, "tried again once the failed read was old");
    }

    /// A drag that changes the conversion of a photo on Auto needs a new Auto on every step: once the photo could not be
    /// read, the next steps keep the shown white balance without reading it.
    #[test]
    fn a_drag_of_the_conversion_does_not_read_an_unreadable_photo_on_every_step() {
        let (mut s, id) = unreadable_auto();
        let shown = s.develop_of(id).unwrap().wb;
        assert_eq!(shown.mode, lightcraft_develop::WbMode::Auto);
        let loads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = loads.clone();
        s.media.file_loader = Some(std::sync::Arc::new(move |_, _, _| {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err("gone".to_string())
        }));
        s.execute("develop.beginInteraction", &json!({"label": "Convert"})).unwrap();
        s.execute("develop.merge", &json!({"settings": {"negative": {"enabled": true}}})).unwrap();
        let first = loads.load(std::sync::atomic::Ordering::SeqCst);
        assert!(first > 0, "the first step tried to read the photo");
        for on in [false, true, false, true] {
            s.execute("develop.merge", &json!({"settings": {"negative": {"enabled": on}}})).unwrap();
        }
        assert_eq!(loads.load(std::sync::atomic::Ordering::SeqCst), first, "the steps did not read the photo again");
        assert_eq!(s.develop_of(id).unwrap().wb, shown);
        age_failed_auto_read(&mut s);
        s.execute("develop.merge", &json!({"settings": {"negative": {"enabled": false}}})).unwrap();
        assert!(loads.load(std::sync::atomic::Ordering::SeqCst) > first, "tried again once the failed read was old");
    }

    /// White balance numbers a merge sets on an Auto photo are a preview inside a drag: cancelling it brings the
    /// original settings back.
    #[test]
    fn numbers_merged_on_an_auto_photo_stay_a_preview_in_a_drag() {
        let (mut s, id) = unreadable_auto();
        let original = s.develop_of(id).unwrap();
        s.execute("develop.beginInteraction", &json!({"label": "Numbers"})).unwrap();
        s.execute("develop.merge", &json!({"settings": {"wb": {"temp": 6100.0, "tint": 9.0}}})).unwrap();
        let shown = s.develop_of(id).unwrap().wb;
        assert_eq!((shown.mode, shown.temp, shown.tint), (lightcraft_develop::WbMode::Auto, 6100.0, 9.0));
        s.execute("develop.cancelInteraction", &json!({})).unwrap();
        assert_eq!(*s.develop_of(id).unwrap(), *original);
    }

    /// Numbers a merge names on an Auto photo are what a drag shows after later edits, and what its end stores: the
    /// same merge outside a drag stores them, and a pixel read would give the photo's own Auto instead.
    #[test]
    fn numbers_merged_on_an_auto_photo_are_stored_when_the_drag_ends() {
        for readable in [false, true] {
            let (mut s, id) = unreadable_auto();
            if readable {
                super::super::autosync_wb::raw_as_shot(&mut s, id, 5200.0, 4.0, false, 1.3);
            }
            s.execute("develop.beginInteraction", &json!({"label": "Numbers"})).unwrap();
            s.execute("develop.merge", &json!({"settings": {"wb": {"temp": 6100.0, "tint": 9.0}}})).unwrap();
            s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5})).unwrap();
            let shown = s.develop_of(id).unwrap().wb;
            assert_eq!((shown.mode, shown.temp, shown.tint), (lightcraft_develop::WbMode::Auto, 6100.0, 9.0), "preview, readable={readable}");
            let r = s.execute("develop.endInteraction", &json!({})).unwrap();
            assert!(r.get("autoWbKept").is_none(), "{r}");
            let d = s.develop_of(id).unwrap();
            assert_eq!((d.wb.mode, d.wb.temp, d.wb.tint), (lightcraft_develop::WbMode::Auto, 6100.0, 9.0), "end, readable={readable}");
            assert_eq!(d.light.exposure, 0.5);
        }
    }

    /// An explicit Auto request in a drag is still worked out on the pixels at its end.
    #[test]
    fn an_auto_request_after_numbers_in_a_drag_is_still_worked_out() {
        let (mut s, id) = unreadable_auto();
        super::super::autosync_wb::raw_as_shot(&mut s, id, 5200.0, 4.0, false, 1.3);
        s.execute("develop.beginInteraction", &json!({"label": "Numbers"})).unwrap();
        s.execute("develop.merge", &json!({"settings": {"wb": {"temp": 6100.0, "tint": 9.0}}})).unwrap();
        s.execute("develop.merge", &json!({"settings": {"wb": {"mode": "auto"}}})).unwrap();
        s.execute("develop.endInteraction", &json!({})).unwrap();
        let wb = s.develop_of(id).unwrap().wb;
        assert_eq!(wb.mode, lightcraft_develop::WbMode::Auto);
        assert_ne!((wb.temp, wb.tint), (6100.0, 9.0), "worked out on the pixels");
    }

    /// When the pixels still don't load at the end, the commit keeps the start's white balance and says so.
    #[test]
    fn a_drag_that_cannot_read_at_its_end_keeps_the_start_white_balance() {
        let (mut s, id) = unreadable_auto();
        s.execute("develop.wb", &json!({"mode": "custom", "temp": 4300.0, "tint": -7.0})).unwrap();
        let custom = s.develop_of(id).unwrap().wb;
        s.execute("develop.beginInteraction", &json!({"label": "Convert"})).unwrap();
        s.execute("develop.merge", &json!({"settings": {"negative": {"enabled": true}, "wb": {"mode": "auto"}}})).unwrap();
        let r = s.execute("develop.endInteraction", &json!({})).unwrap();
        assert_eq!(r["autoWbKept"], json!([id.0]), "{r}");
        assert_eq!(s.develop_of(id).unwrap().wb, custom);
    }

    /// A stored Auto that differs from Auto on the photo's pixels survives a drag that returns to its start, and
    /// the other photos Auto Sync carries it to are not set to Auto.
    #[test]
    fn a_drag_back_to_the_start_keeps_a_stored_auto_that_the_pixels_do_not_give() {
        use super::super::autosync_wb::three_raws;
        let (mut s, [a, b, _]) = three_raws();
        s.execute("develop.negative", &json!({})).unwrap();
        s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
        s.execute("library.select", &json!({"ids": [b.0], "active": b.0})).unwrap();
        s.execute("develop.wb", &json!({"mode": "custom", "temp": 4000.0, "tint": 0.0})).unwrap();
        s.execute("library.select", &json!({"ids": [a.0, b.0], "active": a.0})).unwrap();
        let mut d = (*s.develop_of(a).unwrap()).clone();
        (d.wb.temp, d.wb.tint) = (4321.0, 7.0);
        s.catalog.apply(lightcraft_catalog::Op::SetDevelop { id: a, settings: std::sync::Arc::new(d), label: "x".into(), edited: None }).unwrap();
        let (a_before, b_before, undo) = (s.develop_of(a).unwrap().wb, s.develop_of(b).unwrap().wb, s.undo.len());
        s.execute("develop.beginInteraction", &json!({"label": "Temp"})).unwrap();
        for v in [40.0, 0.0] {
            s.execute("develop.set", &json!({"control": "negative.temp", "value": v})).unwrap();
        }
        s.execute("develop.endInteraction", &json!({})).unwrap();
        assert_eq!(s.develop_of(a).unwrap().wb, a_before);
        assert_eq!(s.develop_of(b).unwrap().wb, b_before);
        assert_eq!(s.undo.len(), undo, "no step for a drag that came back");
    }

    /// Auto numbers an edit brings for the photo itself are stored as they are, not worked out on the photo again. The photo
    /// is unreadable here, so a refresh would keep the white balance it had (and name the photo).
    mod numbers_kept {
        use std::sync::Arc;

        use lightcraft_catalog::{Op, Photo, PhotoId, Source};
        use lightcraft_develop::{WbMode, WhiteBalance};
        use serde_json::json;

        use super::unreadable_auto;
        use crate::Session;

        fn wb(s: &Session, id: PhotoId) -> WhiteBalance {
            s.develop_of(id).unwrap().wb
        }

        fn set_wb(s: &mut Session, id: PhotoId, mode: WbMode, temp: f64, tint: f64) {
            let mut d = (*s.develop_of(id).unwrap()).clone();
            (d.wb.mode, d.wb.temp, d.wb.tint) = (mode, temp, tint);
            s.catalog.apply(Op::SetDevelop { id, settings: Arc::new(d), label: "x".into(), edited: None }).unwrap();
        }

        #[test]
        fn copying_the_before_settings_to_after_restores_their_auto_numbers() {
            for swap in [false, true] {
                let (mut s, id) = unreadable_auto();
                let auto = s.develop_of(id).unwrap();
                s.before.insert(id, auto);
                set_wb(&mut s, id, WbMode::Custom, 7000.0, 5.0);
                s.execute(if swap { "beforeAfter.swap" } else { "beforeAfter.copyBeforeToAfter" }, &json!({})).unwrap();
                let w = wb(&s, id);
                assert_eq!((w.mode, w.temp, w.tint), (WbMode::Auto, 5500.0, 3.0), "swap: {swap}");
            }
        }

        #[test]
        fn resetting_a_white_balance_control_on_an_auto_photo_resets_it() {
            let (mut s, id) = unreadable_auto();
            let r = s.execute("develop.resetControl", &json!({"control": "wb.temp"})).unwrap();
            assert!(r.get("autoWbKept").is_none(), "{r}");
            let w = wb(&s, id);
            assert_eq!((w.mode, w.tint), (WbMode::Auto, 3.0));
            assert_ne!(w.temp, 5500.0, "the temperature was reset");
        }

        #[test]
        fn a_preset_that_names_a_number_and_no_mode_sets_it_on_an_auto_photo() {
            let (mut s, id) = unreadable_auto();
            s.presets.push(lightcraft_develop::Preset {
                id: "user.0.warm".into(),
                name: "Warm".into(),
                group: "User Presets".into(),
                settings: json!({"wb": {"temp": 8000.0}}),
                favorite: false,
                builtin: false,
            });
            let r = s.execute("preset.apply", &json!({"id": "user.0.warm"})).unwrap();
            assert!(r.get("autoWbKept").is_none(), "{r}");
            let w = wb(&s, id);
            assert_eq!((w.mode, w.temp, w.tint), (WbMode::Auto, 8000.0, 3.0));
        }

        #[test]
        fn resetting_edits_keeps_the_auto_numbers_of_the_import_look() {
            let mut s = Session::new();
            let id = PhotoId(1);
            let mut p = Photo::new(
                id,
                Source::File { path: "/lightcraft-no-such-dir/IMG_001.jpg".into() },
                "IMG_001.jpg",
                "JPEG",
                600,
                400,
                "2026-01-01T00:00:00",
            );
            let mut look = (*p.develop).clone();
            (look.wb.mode, look.wb.temp, look.wb.tint) = (WbMode::Auto, 5500.0, 3.0);
            p.import_look = Some(Arc::new(look));
            s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            set_wb(&mut s, id, WbMode::Custom, 9000.0, 20.0);
            s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
            let r = s.execute("develop.reset", &json!({})).unwrap();
            assert!(r.get("autoWbKept").is_none(), "{r}");
            let w = wb(&s, id);
            assert_eq!((w.mode, w.temp, w.tint), (WbMode::Auto, 5500.0, 3.0));
        }
    }

    /// A preview of an Auto preset asks the photo's pixels once, not at every step of a slider drag: an edit that
    /// changes no pixel, camera profile or conversion keeps the Auto that was worked out.
    #[test]
    fn a_preset_preview_keeps_its_auto_across_edits_that_change_no_pixel() {
        let mut s = Session::with_demo();
        let id = s.active().unwrap();
        raw_as_shot(&mut s, id, 5200.0, 4.0, false, 1.3);
        let preset = lightcraft_develop::Preset {
            id: "user.0.auto-foreign".into(),
            name: "Auto foreign".into(),
            group: "User Presets".into(),
            settings: json!({"wb": {"mode": "auto", "temp": 3000.0, "tint": 40.0, "scale": "kelvin"}}),
            favorite: false,
            builtin: false,
        };
        let first = s.preset_applied(id, &preset, 1.0).unwrap();
        assert_eq!(s.auto_wb_memo.len(), 1);
        assert_ne!((first.wb.temp, first.wb.tint), (3000.0, 40.0), "the photo's own Auto");
        for step in 1..4 {
            let mut d = (*s.develop_of(id).unwrap()).clone();
            d.light.exposure = f64::from(step) * 0.1;
            s.catalog.apply(lightcraft_catalog::Op::SetDevelop { id, settings: std::sync::Arc::new(d), label: "x".into(), edited: None }).unwrap();
            let again = s.preset_applied(id, &preset, 1.0).unwrap();
            assert_eq!(again.wb, first.wb, "step {step}");
            assert_eq!(again.light.exposure, f64::from(step) * 0.1, "the preview carries the edit");
        }
        assert_eq!(s.auto_wb_memo.len(), 1, "no read for a step");
        assert_eq!(s.auto_wb_memo[0].1.light.exposure, 0.0, "the entry is the first read's");
    }

    /// The same, for edits that go through the commit: what was worked out for the preview stands across them.
    #[test]
    fn a_preset_preview_keeps_its_auto_across_committed_edits() {
        let mut s = Session::with_demo();
        let id = s.active().unwrap();
        raw_as_shot(&mut s, id, 5200.0, 4.0, false, 1.3);
        let preset = lightcraft_develop::Preset {
            id: "user.0.auto-foreign".into(),
            name: "Auto foreign".into(),
            group: "User Presets".into(),
            settings: json!({"wb": {"mode": "auto", "temp": 3000.0, "tint": 40.0, "scale": "kelvin"}}),
            favorite: false,
            builtin: false,
        };
        let first = s.preset_applied(id, &preset, 1.0).unwrap();
        assert_eq!(s.auto_wb_memo.len(), 1);
        for step in 1..4 {
            s.execute("develop.set", &json!({"control": "light.exposure", "value": f64::from(step) * 0.1})).unwrap();
            assert_eq!(s.auto_wb_memo.len(), 1, "a committed exposure edit keeps the entry (step {step})");
            assert_eq!(s.preset_applied(id, &preset, 1.0).unwrap().wb, first.wb, "step {step}");
        }
        assert_eq!(s.auto_wb_memo[0].1.light.exposure, 0.0, "no read for a step");
    }

    /// The preview of a preset that names white balance numbers and no mode, on an Auto photo, shows what a click
    /// stores: the numbers as the preset names them.
    #[test]
    fn a_numbers_only_preset_previews_what_it_applies() {
        let mut s = Session::with_demo();
        let id = s.active().unwrap();
        raw_as_shot(&mut s, id, 5200.0, 4.0, false, 1.3);
        let mut d = (*s.develop_of(id).unwrap()).clone();
        (d.wb.mode, d.wb.temp, d.wb.tint) = (lightcraft_develop::WbMode::Auto, 4189.0, -29.0);
        s.catalog.apply(lightcraft_catalog::Op::SetDevelop { id, settings: std::sync::Arc::new(d), label: "x".into(), edited: None }).unwrap();
        let preset = lightcraft_develop::Preset {
            id: "user.0.warm".into(),
            name: "Warm".into(),
            group: "User Presets".into(),
            settings: json!({"wb": {"temp": 8000.0}}),
            favorite: false,
            builtin: false,
        };
        let shown = s.preset_applied(id, &preset, 1.0).unwrap();
        s.presets.push(preset);
        s.execute("preset.apply", &json!({"id": "user.0.warm"})).unwrap();
        let stored = s.develop_of(id).unwrap().wb;
        assert_eq!(shown.wb, stored);
        assert_ne!(stored.temp, 4189.0, "the preset's number is set");
    }
}

/// Copy Before to After keeps the active photo's Auto numbers, and gives each photo Auto Sync carries the edit to its
/// own Auto on its new positive.
#[test]
fn copy_before_to_after_gives_the_synced_photos_their_own_auto() {
    use super::autosync_wb::{close, raw_as_shot, three_raws};
    use lightcraft_develop::WbMode;
    let (mut s, [a, b, _]) = three_raws();
    raw_as_shot(&mut s, b, 3300.0, -12.0, false, 1.4);
    // a: As Shot, converted, its Before unconverted; b: converted on an Auto that belongs to another positive
    let set = |s: &mut Session, id: lightcraft_catalog::PhotoId, f: &dyn Fn(&mut lightcraft_develop::DevelopSettings)| {
        let mut d = (*s.develop_of(id).unwrap()).clone();
        f(&mut d);
        s.catalog.apply(lightcraft_catalog::Op::SetDevelop { id, settings: std::sync::Arc::new(d), label: "x".into(), edited: None }).unwrap();
    };
    set(&mut s, a, &|d| d.wb.mode = WbMode::AsShot);
    let before = s.develop_of(a).unwrap();
    s.before.insert(a, before);
    set(&mut s, a, &|d| d.negative.enabled = true);
    set(&mut s, b, &|d| {
        d.negative.enabled = true;
        (d.wb.mode, d.wb.temp, d.wb.tint) = (WbMode::Auto, 5187.0, 3.0);
    });
    s.execute("beforeAfter.copyBeforeToAfter", &json!({})).unwrap();
    assert!(!s.develop_of(a).unwrap().negative.enabled);
    let d = s.develop_of(b).unwrap();
    assert!(!d.negative.enabled, "the conversion went to the synced photo");
    assert_eq!(d.wb.mode, WbMode::Auto);
    let src = s.source_now(b, crate::media::SourceLevel::Thumb).unwrap();
    let own = lightcraft_pipeline::auto::auto_wb(&src, &s.source_info(b));
    let shown = lightcraft_pipeline::local::effective_wb(&s.source_info(b), &d);
    assert!(close(shown, own), "the synced photo's Auto is its own: {shown:?}, expected {own:?}");
}

/// A straightened crop is measured as the render shows it, not as the box of the unturned scan.
#[test]
fn the_measurement_follows_a_straightened_crop() {
    let mut s = Session::with_demo();
    s.execute("crop.set", &json!({"rect": [0.1, 0.1, 0.9, 0.9], "angle": 0.0})).unwrap();
    s.execute("develop.negative", &json!({"on": false, "measure": true})).unwrap();
    let flat = negative(&s).measured.unwrap();
    s.execute("crop.set", &json!({"rect": [0.1, 0.1, 0.9, 0.9], "angle": 12.0})).unwrap();
    s.execute("develop.negative", &json!({"on": false, "measure": true})).unwrap();
    let turned = negative(&s).measured.unwrap();
    assert_ne!(flat, turned, "the turned crop covers other pixels");
    assert!(turned.base.iter().chain(&turned.black).chain(&turned.white).chain(&turned.balance).all(|v| v.is_finite()));
}

/// Lens and perspective adjustments are not part of the film: a turned crop is measured from the
/// same pixels with or without them.
#[test]
fn a_straightened_measurement_ignores_optics() {
    let mut s = Session::with_demo();
    s.execute("crop.set", &json!({"rect": [0.1, 0.1, 0.9, 0.9], "angle": 12.0})).unwrap();
    s.execute("develop.negative", &json!({"on": false, "measure": true})).unwrap();
    let plain = negative(&s).measured.unwrap();
    for (control, value) in [("optics.vignetting", 100), ("optics.distortion", 50), ("geometry.vertical", 40)] {
        s.execute("develop.set", &json!({"control": control, "value": value})).unwrap();
    }
    s.execute("develop.negative", &json!({"on": false, "measure": true})).unwrap();
    assert_eq!(negative(&s).measured.unwrap(), plain);
}

/// A scan with a colour cast, as `the_mixer_neutral_pick_reads_the_positive` makes one.
fn cast_scan() -> Session {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    super::autosync_wb::raw_as_shot(&mut s, id, 5200.0, 0.0, false, 1.3);
    s
}

/// "neutral" brings the channel medians together, so a scan with a cast gets a balance; "scene"
/// keeps the cast and has none. Each is one undo step, and the choice is stated.
#[test]
fn the_balance_choice_measures_the_scan_again_in_one_edit() {
    let mut s = cast_scan();
    let r = s.execute("develop.negative", &json!({})).unwrap();
    assert_eq!(r["balance"], "neutral", "{r}");
    let neutral = negative(&s);
    assert!(neutral.measure_neutral);
    let m = neutral.measured.unwrap();
    assert_ne!(m.balance, [1.0; 3], "a cast is balanced out");

    let r = s.execute("develop.negative", &json!({"balance": "scene"})).unwrap();
    assert_eq!(r["balance"], "scene", "{r}");
    let scene = negative(&s);
    assert!(!scene.measure_neutral);
    let m2 = scene.measured.unwrap();
    assert_eq!(m2.balance, [1.0; 3], "the scene keeps its colour");
    assert_ne!(m, m2);
    // the conversion renders differently, so a cached render of the other choice is not reused
    let hash = |n: lightcraft_develop::Negative| lightcraft_develop::DevelopSettings { negative: n, ..Default::default() }.hash64();
    // (the same Negative but for the choice: the measurements differ too, which would tell the hashes apart alone)
    let choice_alone = lightcraft_develop::Negative { measure_neutral: false, ..neutral.clone() };
    assert_ne!(hash(neutral.clone()), hash(choice_alone));
    assert_ne!(hash(neutral.clone()), hash(scene));

    // one undo step: back to the neutral choice and its measurement
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(negative(&s), neutral);

    // the same choice again leaves the settings as they are (the command is an edit all the same, with no change in it)
    s.execute("develop.negative", &json!({"balance": "neutral"})).unwrap();
    assert_eq!(negative(&s), neutral);
}

#[test]
fn measuring_again_and_switching_on_keep_the_stored_balance() {
    let mut s = cast_scan();
    s.execute("develop.negative", &json!({"balance": "scene"})).unwrap();
    s.execute("develop.negative", &json!({"measure": true})).unwrap();
    let n = negative(&s);
    assert!(!n.measure_neutral);
    assert_eq!(n.measured.unwrap().balance, [1.0; 3]);
    // off keeps the choice, and switching on again does not reset it
    s.execute("develop.negative", &json!({"on": false})).unwrap();
    assert!(!negative(&s).measure_neutral);
    s.execute("develop.negative", &json!({})).unwrap();
    let n = negative(&s);
    assert!(n.enabled && !n.measure_neutral, "switching on again keeps the choice");
    assert_eq!(n.measured.unwrap().balance, [1.0; 3], "and the measurement it made");
    s.execute("develop.negative", &json!({"on": false})).unwrap();
    // a change while off measures too
    s.execute("develop.negative", &json!({"on": false, "balance": "neutral"})).unwrap();
    let n = negative(&s);
    assert!(!n.enabled && n.measure_neutral);
    assert_ne!(n.measured.unwrap().balance, [1.0; 3]);
    // the picker's first measurement uses the stored choice too
    // (the choice is stored without a measurement, so the picker measures first)
    let mut t = cast_scan();
    t.execute("develop.merge", &json!({"settings": {"negative": {"measure_neutral": false}}})).unwrap();
    assert!(!negative(&t).measure_neutral && negative(&t).measured.is_none());
    t.execute("develop.negativePick", &json!({"x": 0.5, "y": 0.5})).unwrap();
    let scene = negative(&t).measured.unwrap().balance;
    let mut u = cast_scan();
    u.execute("develop.negativePick", &json!({"x": 0.5, "y": 0.5})).unwrap();
    assert!(negative(&u).measure_neutral);
    assert_ne!(scene, negative(&u).measured.unwrap().balance);
    assert!(!negative(&t).measure_neutral);
}

#[test]
fn a_bad_balance_is_an_error_and_changes_nothing() {
    let mut s = cast_scan();
    s.execute("develop.negative", &json!({})).unwrap();
    let before = negative(&s);
    for p in [
        json!({"balance": "auto"}),
        json!({"balance": true}),
        json!({"balance": 1}),
        json!({"balance": "Scene"}),
        json!({"balance": "scene", "tone": "spicy"}),
    ] {
        assert!(s.execute("develop.negative", &p).is_err(), "{p}");
        assert_eq!(negative(&s), before, "{p}");
    }
}

/// A merge that changes only the balance choice measures the scan again with it, as
/// `develop.negative` does, so the stored measurement stays the one its choice makes. One that
/// carries its own measurement keeps it, and without a measurement the choice is just stored.
#[test]
fn a_merge_of_the_balance_choice_alone_measures_again() {
    let choice = |neutral: bool| json!({"settings": {"negative": {"measure_neutral": neutral}}});
    let mut s = cast_scan();
    s.execute("develop.negative", &json!({})).unwrap();
    let neutral = negative(&s);
    s.execute("develop.merge", &choice(false)).unwrap();
    let merged = negative(&s);
    assert!(!merged.measure_neutral);
    assert_ne!(merged.measured, neutral.measured, "the neutral measurement was replaced");
    let mut t = cast_scan();
    t.execute("develop.negative", &json!({"balance": "scene"})).unwrap();
    assert_eq!(merged.measured, negative(&t).measured, "as develop.negative with that balance measures");
    // and back
    s.execute("develop.merge", &choice(true)).unwrap();
    assert_eq!(negative(&s).measured, neutral.measured);
    // a complete pair is kept as it comes
    let pair = json!({"settings": {"negative": {"measure_neutral": false, "measured": neutral.measured}}});
    s.execute("develop.merge", &pair).unwrap();
    let n = negative(&s);
    assert_eq!((n.measure_neutral, n.measured), (false, neutral.measured));
    // without a measurement the choice is stored and nothing is measured
    let mut u = cast_scan();
    u.execute("develop.merge", &choice(false)).unwrap();
    let n = negative(&u);
    assert!(!n.measure_neutral && n.measured.is_none() && !n.enabled);
}

/// A preset that names only the balance choice acts as a merge of it.
#[test]
fn a_preset_of_the_balance_choice_alone_measures_again() {
    let mut s = cast_scan();
    s.execute("develop.negative", &json!({})).unwrap();
    let neutral = negative(&s);
    s.presets.push(lightcraft_develop::Preset {
        id: "user.scene".into(),
        name: "Scene".into(),
        group: "Test".into(),
        settings: json!({"negative": {"measure_neutral": false}}),
        favorite: false,
        builtin: false,
    });
    s.execute("preset.apply", &json!({"id": "user.scene"})).unwrap();
    let n = negative(&s);
    assert!(!n.measure_neutral);
    assert_ne!(n.measured, neutral.measured);
    let mut t = cast_scan();
    t.execute("develop.negative", &json!({"balance": "scene"})).unwrap();
    assert_eq!(n.measured, negative(&t).measured);
}

/// `preset.apply` stores a constrained crop as composed, so a measurement it makes is of that
/// crop: Measure Again then reads the same rectangle and gives the same numbers.
#[test]
fn a_preset_measures_the_crop_it_stores() {
    let mut s = cast_scan();
    let id = s.active().unwrap();
    s.execute("develop.negative", &json!({})).unwrap();
    s.execute("develop.merge", &json!({"settings": {"crop": {"geometry": {"rect": [0.0, 0.0, 1.0, 1.0]}}}})).unwrap();
    s.presets.push(lightcraft_develop::Preset {
        id: "user.shrunk".into(),
        name: "Shrunk".into(),
        group: "Test".into(),
        settings: json!({"geometry": {"constrain_crop": true, "scale": 50.0}, "negative": {"measure_neutral": false}}),
        favorite: false,
        builtin: false,
    });
    s.execute("preset.apply", &json!({"id": "user.shrunk"})).unwrap();
    let applied = s.develop_of(id).unwrap();
    assert!(applied.geometry.constrain_crop && !applied.negative.measure_neutral);
    let stored = applied.negative.measured;
    s.execute("develop.negative", &json!({"measure": true})).unwrap();
    assert_eq!(negative(&s).measured, stored, "Measure Again reads the crop the preset stored");
}

/// A crop with an area that has no pixels at the size of the scan (a hair-thin one from
/// `develop.merge`) is an error, not a measurement of the whole scan; nothing changes.
#[test]
fn a_crop_without_pixels_is_not_measured_as_the_whole_scan() {
    for angle in [0.0, 12.0] {
        let mut s = Session::with_demo();
        s.execute("develop.negative", &json!({})).unwrap();
        let before = negative(&s);
        let crop = json!({"crop": {"geometry": {"rect": [0.5, 0.5, 0.5001, 0.5001], "angle": angle}}});
        s.execute("develop.merge", &json!({"settings": crop})).unwrap();
        let tiny = s.develop_of(s.active().unwrap()).unwrap().crop.geometry.rect;
        assert!(!tiny.is_empty(), "the merge kept the crop: {tiny:?}");
        for p in [json!({"measure": true}), json!({"on": false, "measure": true}), json!({"balance": "scene"})] {
            let e = s.execute("develop.negative", &p).expect_err("too small to measure");
            assert!(e.to_string().contains("too small"), "{e}");
            assert_eq!(negative(&s), before, "nothing changed by {p}");
        }
    }
}

/// A crop narrower than a pixel is rejected by its extent, not by where its endpoints round to:
/// 0.2 px wide across a pixel boundary has endpoints that round to a one-column crop.
#[test]
fn a_crop_narrower_than_a_pixel_is_not_measured_with_or_without_straightening() {
    for angle in [0.0, 12.0] {
        let mut s = Session::with_demo();
        s.execute("develop.negative", &json!({})).unwrap();
        let before = negative(&s);
        let id = s.active().unwrap();
        let w = s.source_now(id, crate::media::SourceLevel::Preview).unwrap().width as f64;
        let (x0, x1) = (100.4 / w, 100.6 / w);
        let crop = json!({"crop": {"geometry": {"rect": [x0, 0.2, x1, 0.8], "angle": angle}}});
        s.execute("develop.merge", &json!({"settings": crop})).unwrap();
        let e = s.execute("develop.negative", &json!({"measure": true})).expect_err("too small to measure");
        assert!(e.to_string().contains("too small"), "angle {angle}: {e}");
        assert_eq!(negative(&s), before, "nothing changed at angle {angle}");
    }
}

/// Switching on measures a scan that has no measurement: with such a crop it is an error too.
#[test]
fn switching_on_with_a_crop_without_pixels_is_an_error() {
    let mut s = Session::with_demo();
    s.execute("develop.merge", &json!({"settings": {"crop": {"geometry": {"rect": [0.5, 0.5, 0.5001, 0.5001]}}}})).unwrap();
    assert!(s.execute("develop.negative", &json!({})).is_err());
    assert!(!negative(&s).enabled && negative(&s).measured.is_none());
}

/// Auto Sync sends a measurement with the choice it was made with: a photo measured the other way
/// does not keep its own choice beside the active photo's measurement.
#[test]
fn auto_sync_sends_the_measurement_with_its_balance_choice() {
    use super::autosync_wb::three_raws;
    let (mut s, [a, b, _]) = three_raws();
    s.execute("develop.autoSync", &json!({"on": false})).unwrap();
    let neutral = |s: &Session, id| s.develop_of(id).unwrap().negative.measure_neutral;
    s.execute("library.select", &json!({"ids": [a.0], "active": a.0})).unwrap();
    s.execute("develop.negative", &json!({})).unwrap();
    s.execute("library.select", &json!({"ids": [b.0], "active": b.0})).unwrap();
    s.execute("develop.negative", &json!({"balance": "scene"})).unwrap();
    assert!(!neutral(&s, b));
    // A's crop changes with Auto Sync off, then A is measured again beside B with it on
    s.execute("library.select", &json!({"ids": [a.0], "active": a.0})).unwrap();
    s.execute("crop.set", &json!({"rect": [0.3, 0.3, 0.9, 0.9]})).unwrap();
    s.execute("library.select", &json!({"ids": [a.0, b.0], "active": a.0})).unwrap();
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    s.execute("develop.negative", &json!({"measure": true})).unwrap();
    let (da, db) = (s.develop_of(a).unwrap(), s.develop_of(b).unwrap());
    assert_eq!(db.negative.measured, da.negative.measured, "B got A's measurement");
    assert!(neutral(&s, a) && neutral(&s, b), "and the choice it was made with");
}

/// A turned crop that lies outside the scan has no pixels to measure: it is not the whole scan.
#[test]
fn a_turned_crop_outside_the_scan_is_not_measured() {
    let mut s = Session::with_demo();
    s.execute("develop.negative", &json!({})).unwrap();
    let before = negative(&s);
    let crop = json!({"crop": {"geometry": {"rect": [2.0, 2.0, 3.0, 3.0], "angle": 12.0}}});
    s.execute("develop.merge", &json!({"settings": crop})).unwrap();
    let e = s.execute("develop.negative", &json!({"measure": true})).expect_err("outside the scan");
    assert!(e.to_string().contains("too small"), "{e}");
    assert_eq!(negative(&s), before);
}

/// A choice changed on a photo without a measurement does not clear another photo's measurement,
/// which keeps the choice it was made with; a photo without one takes the new choice. Clearing a
/// measurement on the active photo clears it on the others.
#[test]
fn auto_sync_a_choice_without_a_measurement_leaves_a_measured_photo_whole() {
    use super::autosync_wb::three_raws;
    let (mut s, [a, b, c]) = three_raws();
    let of = |s: &Session, id: lightcraft_catalog::PhotoId| s.develop_of(id).unwrap().negative.clone();
    s.execute("library.select", &json!({"ids": [b.0], "active": b.0})).unwrap();
    s.execute("develop.negative", &json!({})).unwrap();
    let own = of(&s, b);
    assert!(own.measured.is_some() && own.measure_neutral);
    s.execute("library.select", &json!({"ids": [a.0, b.0, c.0], "active": a.0})).unwrap();
    assert!(of(&s, a).measured.is_none());
    s.execute("develop.merge", &json!({"settings": {"negative": {"measure_neutral": false}}})).unwrap();
    assert!(!of(&s, a).measure_neutral);
    assert_eq!(of(&s, b).measured, own.measured, "B keeps its measurement");
    assert!(of(&s, b).measure_neutral, "and the choice it was made with");
    assert!(!of(&s, c).measure_neutral, "a photo without one takes the choice");
    // a real clear on the active photo clears the others
    s.execute("library.select", &json!({"ids": [a.0], "active": a.0})).unwrap();
    s.execute("develop.negative", &json!({"measure": true})).unwrap();
    s.execute("library.select", &json!({"ids": [a.0, b.0], "active": a.0})).unwrap();
    s.execute("develop.merge", &json!({"settings": {"negative": {"measured": null}}})).unwrap();
    assert!(of(&s, a).measured.is_none());
    assert!(of(&s, b).measured.is_none(), "cleared on A, cleared on B");
}

/// A preset that names only the balance choice measures the scan again in its preview, as applying it
/// does: hover and click show the same colors. The preview is remembered; one that does not change the
/// choice decodes nothing.
#[test]
fn the_preset_preview_measures_for_a_changed_choice() {
    let mut s = cast_scan();
    let id = s.active().unwrap();
    s.execute("develop.negative", &json!({})).unwrap();
    let before = s.develop_of(id).unwrap();
    assert!(before.negative.measure_neutral);
    let mut preset = s.presets[0].clone();
    preset.id = "test.scene".into();
    preset.name = "Scene balance".into();
    preset.settings = json!({"negative": {"measure_neutral": false}});
    s.presets.push(preset.clone());
    let shown = s.preset_applied(id, &preset, 1.0).unwrap();
    assert!(!shown.negative.measure_neutral);
    assert_ne!(shown.negative.measured, before.negative.measured, "the preview has the other choice's measurement");
    assert_eq!(s.auto_wb_memo.len(), 1);
    assert_eq!(s.preset_applied(id, &preset, 1.0).unwrap(), shown);
    assert_eq!(s.auto_wb_memo.len(), 1, "worked out once");
    s.execute("preset.apply", &json!({"id": preset.id})).unwrap();
    assert_eq!(*s.develop_of(id).unwrap(), shown, "a click commits what the hover showed");
    // a preset that leaves the choice alone costs nothing
    s.auto_wb_memo.clear();
    preset.settings = json!({"light": {"exposure": 1.0}});
    s.preset_applied(id, &preset, 1.0).unwrap();
    assert!(s.auto_wb_memo.is_empty());
}

/// Two presets can compose to the same settings while only one measures again: one that names the current
/// measurement keeps it, one that only switches the balance choice measures the scan. Each preview is what
/// applying that preset commits, whichever was previewed first.
#[test]
fn previews_of_presets_that_measure_differently_are_not_mixed_up() {
    let converted = || {
        let mut s = cast_scan();
        s.execute("develop.negative", &json!({})).unwrap();
        s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
        s
    };
    let mut s = converted();
    let id = s.active().unwrap();
    let measured = s.develop_of(id).unwrap().negative.measured;
    let mut switch = s.presets[0].clone();
    switch.id = "test.switch".into();
    switch.settings = json!({"negative": {"measure_neutral": false, "temp": -40}});
    let mut names = switch.clone();
    names.id = "test.names".into();
    names.settings = json!({"negative": {"measure_neutral": false, "temp": -40, "measured": measured}});
    s.presets.push(switch.clone());
    s.presets.push(names.clone());
    let shown_switch = s.preset_applied(id, &switch, 1.0).unwrap();
    let shown_names = s.preset_applied(id, &names, 1.0).unwrap();
    assert_ne!(shown_switch.negative.measured, shown_names.negative.measured, "only one measures again");
    // (previewed again in the other order, each entry is reused)
    assert_eq!(s.preset_applied(id, &names, 1.0).unwrap(), shown_names);
    assert_eq!(s.preset_applied(id, &switch, 1.0).unwrap(), shown_switch);
    assert_eq!(s.auto_wb_memo.len(), 2);
    for (preset, shown) in [(&switch, shown_switch), (&names, shown_names)] {
        let mut fresh = converted();
        fresh.presets.push(preset.clone());
        fresh.execute("preset.apply", &json!({"id": preset.id})).unwrap();
        assert_eq!(*fresh.develop_of(id).unwrap(), shown, "{}", preset.id);
    }
}

/// A preview whose measurement failed (the scan did not load) measures again once its entry is old, and shows the
/// measurement then.
#[test]
fn a_preview_whose_measurement_failed_measures_again_when_old() {
    let (mut s, id) = super::negative::auto_wb_follows::unreadable_auto();
    let mut measured = cast_scan();
    measured.execute("develop.negative", &json!({})).unwrap();
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.negative = measured.develop_of(measured.active().unwrap()).unwrap().negative.clone();
    s.catalog.apply(lightcraft_catalog::Op::SetDevelop { id, settings: std::sync::Arc::new(d), label: "x".into(), edited: None }).unwrap();
    let mut preset = s.presets[0].clone();
    preset.settings = json!({"negative": {"measure_neutral": false}});
    let before = s.develop_of(id).unwrap();
    let shown = s.preset_applied(id, &preset, 1.0).unwrap();
    assert_eq!(shown.negative.measured, before.negative.measured, "nothing measured, the photo's own settings");
    assert!(s.auto_wb_memo.iter().all(|m| m.3.is_some()), "the failure is remembered");
    super::autosync_wb::raw_as_shot(&mut s, id, 5200.0, 0.0, false, 1.3);
    assert_eq!(s.preset_applied(id, &preset, 1.0).unwrap(), shown, "not again at once");
    let old = web_time::Instant::now().checked_sub(crate::presets::AUTO_WB_RETRY * 2).expect("an instant in the past");
    s.auto_wb_memo[0].3 = Some(old);
    let again = s.preset_applied(id, &preset, 1.0).unwrap();
    assert_ne!(again.negative.measured, before.negative.measured, "measured when old");
    assert!(s.auto_wb_memo.iter().all(|m| m.3.is_none()), "the new answer is a success");
}

/// The picker's first measurement refuses a turned crop clear of the scan too, and stores nothing.
#[test]
fn the_picker_does_not_measure_a_turned_crop_clear_of_the_scan() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let src = s.source_now(id, crate::media::SourceLevel::Preview).unwrap();
    let (w, h) = (src.width as f64, src.height as f64);
    // a small box at the corner of the bounding box of the scan turned 45 degrees, where no scan pixel is
    let bw = (w + h) * std::f64::consts::FRAC_1_SQRT_2;
    let (bx, by) = ((w - bw) / 2.0, (h - bw) / 2.0);
    let rect = [bx / w, by / h, (bx + 0.02 * bw) / w, (by + 0.02 * bw) / h];
    s.execute("develop.merge", &json!({"settings": {"crop": {"geometry": {"rect": rect, "angle": 45.0}}}})).unwrap();
    let before = negative(&s);
    let e = s.execute("develop.negativePick", &json!({"x": 0.5, "y": 0.5})).expect_err("nothing to measure under the crop");
    assert!(e.to_string().contains("too small"), "{e}");
    assert_eq!(negative(&s), before);
}

/// One merge that turns Constrain Crop on and changes the balance choice measures the crop the edit
/// stores (fitted to the warp), as the same two edits one after the other do.
#[test]
fn a_merge_measures_the_crop_it_stores() {
    let settings = |n: serde_json::Value, g: serde_json::Value| json!({"settings": {"negative": n, "geometry": g}});
    let measured = |s: &Session| negative(s).measured.unwrap();
    let mut together = cast_scan();
    together.execute("develop.negative", &json!({})).unwrap();
    let full = measured(&together);
    together.execute("develop.merge", &settings(json!({"measure_neutral": false}), json!({"scale": 50, "constrain_crop": true}))).unwrap();
    let mut apart = cast_scan();
    apart.execute("develop.negative", &json!({})).unwrap();
    apart.execute("develop.merge", &json!({"settings": {"geometry": {"scale": 50, "constrain_crop": true}}})).unwrap();
    let fitted = |s: &Session| s.develop_of(s.active().unwrap()).unwrap().crop.geometry.rect;
    assert!(fitted(&apart).width() < 1.0, "the fit shrank the crop: {:?}", fitted(&apart));
    assert_eq!(fitted(&together), fitted(&apart));
    assert_eq!(measured(&apart), full, "the fit alone keeps the measurement");
    apart.execute("develop.merge", &json!({"settings": {"negative": {"measure_neutral": false}}})).unwrap();
    assert_eq!(measured(&together), measured(&apart));
    assert_ne!(measured(&together), full, "the scan reads differently under the fitted crop");
    // a measurement the edit brings is kept
    let mut given = cast_scan();
    given.execute("develop.negative", &json!({})).unwrap();
    let m = measured(&given);
    given
        .execute("develop.merge", &settings(json!({"measure_neutral": false, "measured": m}), json!({"scale": 50, "constrain_crop": true})))
        .unwrap();
    assert_eq!(measured(&given), m);
}

/// The film preset is a look, not a record of what was shot: choosing "Portra 400" leaves the photo's film
/// stock, film camera and film lens as the photographer set them (empty when none was).
#[test]
fn a_film_preset_does_not_fill_the_film_fields() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let film = |s: &Session| {
        let m = &s.catalog.photo(id).unwrap().meta;
        (m.film_stock.clone(), m.film_camera.clone(), m.film_lens.clone())
    };
    s.execute("develop.negative", &json!({"preset": "portra400"})).unwrap();
    assert_eq!(film(&s), Default::default());
    s.execute("photo.setMeta", &json!({"filmStock": "Ilford HP5 Plus"})).unwrap();
    s.execute("develop.negative", &json!({"preset": "portra160"})).unwrap();
    assert_eq!(film(&s), ("Ilford HP5 Plus".to_string(), String::new(), String::new()));
}

/// A film scan with a holder, a film base border, sprocket holes and an exposed frame `[x0, y0, x1,
/// y1]` (normalized in the straightened frame), turned by `angle` degrees as a crop turns it.
fn insert_film_scan(s: &mut Session, frame: Option<[f32; 4]>, angle: f32) {
    use crate::media::SourceLevel;
    let (w, h) = (360usize, 240usize);
    let (sin, cos) = angle.to_radians().sin_cos();
    let mut img = lightcraft_raster::Rgb32f::new(w, h);
    for (i, px) in img.data.iter_mut().enumerate() {
        let (x, y) = ((i % w) as f32 + 0.5 - w as f32 / 2.0, (i / w) as f32 + 0.5 - h as f32 / 2.0);
        let (u, v) = ((x * cos - y * sin) / w as f32 + 0.5, (x * sin + y * cos) / h as f32 + 0.5);
        let ripple = 0.02 * (((i * 7919) % 1000) as f32 / 500.0 - 1.0);
        *px = match frame {
            None => [0.5 + ripple; 3],
            Some(_) if !(0.04..0.96).contains(&u) || !(0.08..0.92).contains(&v) => [0.004; 3],
            Some(f) if u >= f[0] && u < f[2] && v >= f[1] && v < f[3] => {
                let k = 0.3 + 0.2 * ((u * 40.0).sin() + (v * 50.0).cos()) + ripple;
                [0.8 * k, 0.45 * k, 0.2 * k]
            }
            Some(_) if (u * 22.0).fract() > 0.3 && (u * 22.0).fract() < 0.7 && ((0.1..0.15).contains(&v) || (0.85..0.9).contains(&v)) => [0.95; 3],
            Some(_) => [0.8 + ripple, 0.45 + ripple, 0.2 + ripple],
        };
    }
    let id = s.active().unwrap();
    let info = lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() };
    s.media.insert_with_info(id, SourceLevel::Preview, std::sync::Arc::new(img), info);
}

fn crop_of(s: &Session) -> lightcraft_geom::CropGeometry {
    s.develop_of(s.active().unwrap()).unwrap().crop.geometry
}

const FRAME: [f32; 4] = [0.15, 0.2, 0.85, 0.8];

fn inside_frame(g: &lightcraft_geom::CropGeometry, angle: f32) -> bool {
    // the crop's corners, turned back to the scan and into the true straightened frame, lie in the frame
    let (w, h) = (360.0, 240.0);
    let (sin, cos) = (angle as f64).to_radians().sin_cos();
    let (sg, cg) = g.angle.to_radians().sin_cos();
    g.rect.corners().iter().all(|p| {
        let (dx, dy) = (p.x * w - w / 2.0, p.y * h - h / 2.0);
        let (sx, sy) = (dx * cg + dy * sg, -dx * sg + dy * cg);
        let (u, v) = ((sx * cos - sy * sin) / w + 0.5, (sx * sin + sy * cos) / h + 0.5);
        u >= FRAME[0] as f64 - 0.01 && u <= FRAME[2] as f64 + 0.01 && v >= FRAME[1] as f64 - 0.01 && v <= FRAME[3] as f64 + 0.01
    })
}

#[test]
fn crop_to_frame_crops_inside_the_frame_and_measures_again() {
    for angle in [0.0f32, -4.0, 6.0] {
        let mut s = Session::with_demo();
        insert_film_scan(&mut s, Some(FRAME), angle);
        s.execute("develop.negative", &json!({})).unwrap();
        let before = negative(&s).measured.expect("measured when switched on");
        let r = s.execute("crop.toFilmFrame", &json!({})).unwrap();
        assert_eq!(r["measured"], true, "{r}");
        let g = crop_of(&s);
        assert!(inside_frame(&g, angle), "angle {angle}: crop {g:?}");
        assert!(g.rect.width() * g.rect.height() > 0.9 * 0.6 * 0.7, "angle {angle}: crop {g:?} covers most of the frame");
        assert!((g.angle - angle as f64).abs() < 0.5, "angle {angle}: {}", g.angle);
        assert!((r["angle"].as_f64().unwrap() - g.angle).abs() < 1e-9, "{r}");
        let after = negative(&s).measured.expect("still measured");
        assert_ne!(after, before, "the measurement reads the frame, not the holder");
        // one step takes back the crop and the measurement
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(crop_of(&s), lightcraft_geom::CropGeometry::default());
        assert_eq!(negative(&s).measured, Some(before));
    }
}

/// Crop to Frame measures the new crop with the border the photo keeps, as Measure Again does.
#[test]
fn crop_to_frame_measures_with_the_photos_border() {
    let mut s = Session::with_demo();
    insert_film_scan(&mut s, Some(FRAME), 2.0);
    s.execute("develop.negative", &json!({"border": 20})).unwrap();
    s.execute("crop.toFilmFrame", &json!({})).unwrap();
    let n = negative(&s);
    assert_eq!(n.measure_border, 0.2, "the border stays the photo's");
    let cropped = n.measured.expect("measured");
    s.execute("develop.negative", &json!({"measure": true})).unwrap();
    assert_eq!(negative(&s).measured, Some(cropped), "the same crop, measured again with the photo's border");
    s.execute("develop.negative", &json!({"border": 8, "measure": true})).unwrap();
    assert_ne!(negative(&s).measured, Some(cropped), "the border changes this measurement");
}

#[test]
fn crop_to_frame_only_crops_when_the_conversion_is_off() {
    let mut s = Session::with_demo();
    insert_film_scan(&mut s, Some(FRAME), 2.0);
    let r = s.execute("crop.toFilmFrame", &json!({"margin": 3})).unwrap();
    assert_eq!(r["measured"], false, "{r}");
    let n = negative(&s);
    assert!(!n.enabled && n.measured.is_none());
    let wide = crop_of(&s);
    assert!(inside_frame(&wide, 2.0), "{wide:?}");
    s.execute("crop.toFilmFrame", &json!({"margin": 0})).unwrap();
    let tight = crop_of(&s);
    assert!(tight.rect.width() > wide.rect.width(), "a smaller margin crops closer: {tight:?} vs {wide:?}");
}

/// A detected frame belongs to the scan it was found on: Auto Sync does not carry it to the other selected photos.
#[test]
fn crop_to_frame_does_not_sync_the_crop_to_the_selection() {
    let mut s = Session::with_demo();
    insert_film_scan(&mut s, Some(FRAME), 2.0);
    let a = s.active().unwrap();
    let b = s.visible_cloned().into_iter().map(|p| p.0).find(|id| *id != a.0).map(crate::PhotoId).unwrap();
    let own = s.develop_of(b).unwrap().crop.geometry;
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    s.execute("library.select", &json!({"ids": [a.0, b.0], "active": a.0})).unwrap();
    s.execute("crop.toFilmFrame", &json!({})).unwrap();
    assert_ne!(crop_of(&s), lightcraft_geom::CropGeometry::default(), "the active photo is cropped");
    assert_eq!(s.develop_of(b).unwrap().crop.geometry, own, "the other photo keeps its crop");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(crop_of(&s), lightcraft_geom::CropGeometry::default());
}

/// With a slider drag open on the photo the crop would be committed from the settings that carry the drag's preview, so Cancel
/// and Undo could not take the preview back: the command refuses and touches nothing.
#[test]
fn crop_to_frame_refuses_while_a_slider_drag_is_open_on_the_photo() {
    let mut s = Session::with_demo();
    insert_film_scan(&mut s, Some(FRAME), 2.0);
    let id = s.active().unwrap();
    let start = s.develop_of(id).unwrap();
    let depth = s.undo.len();
    s.execute("develop.beginInteraction", &json!({"label": "Exposure"})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.5})).unwrap();
    let previewed = s.develop_of(id).unwrap();
    assert_ne!(previewed, start);
    let e = s.execute("crop.toFilmFrame", &json!({})).unwrap_err();
    assert!(e.to_string().contains("slider drag in progress"), "{e}");
    assert_eq!(s.develop_of(id).unwrap(), previewed);
    assert_eq!(s.undo.len(), depth);
    s.execute("develop.cancelInteraction", &json!({})).unwrap();
    assert_eq!(s.develop_of(id).unwrap(), start);
}

#[test]
fn crop_to_frame_without_a_frame_changes_nothing() {
    let mut s = Session::with_demo();
    insert_film_scan(&mut s, None, 0.0);
    s.execute("develop.negative", &json!({})).unwrap();
    let id = s.active().unwrap();
    let before = s.develop_of(id).unwrap();
    let e = s.execute("crop.toFilmFrame", &json!({})).unwrap_err();
    assert!(e.to_string().contains("no frame"), "{e}");
    assert_eq!(s.develop_of(id).unwrap(), before);
    for p in [json!({"margin": -1}), json!({"margin": 11}), json!({"margin": "x"})] {
        assert!(s.execute("crop.toFilmFrame", &p).is_err(), "{p}");
    }
    assert_eq!(s.develop_of(id).unwrap(), before);
}

/// A frame on a plain film base with no holder and no sprocket holes, as a flatbed scan of one
/// frame shows it.
fn insert_flatbed_scan(s: &mut Session) {
    use crate::media::SourceLevel;
    let (w, h) = (360usize, 240usize);
    let mut img = lightcraft_raster::Rgb32f::new(w, h);
    for (i, px) in img.data.iter_mut().enumerate() {
        let (u, v) = ((i % w) as f32 / w as f32, (i / w) as f32 / h as f32);
        let ripple = 0.02 * (((i * 7919) % 1000) as f32 / 500.0 - 1.0);
        *px = if (FRAME[0]..FRAME[2]).contains(&u) && (FRAME[1]..FRAME[3]).contains(&v) {
            let k = 0.3 + 0.2 * ((u * 40.0).sin() + (v * 50.0).cos()) + ripple;
            [0.8 * k, 0.45 * k, 0.2 * k]
        } else {
            [0.8 + ripple, 0.45 + ripple, 0.2 + ripple]
        };
    }
    let id = s.active().unwrap();
    let info = lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() };
    s.media.insert_with_info(id, SourceLevel::Preview, std::sync::Arc::new(img), info);
}

/// A 35 mm strip to scale (6.5 px per mm): the holder on both long edges, holes every 4.75 mm 2 mm
/// from the film's edges, and a 36 x 24 mm frame with a neighbor at each end.
fn insert_35mm_scan(s: &mut Session) {
    use crate::media::SourceLevel;
    let (w, h, k) = (480usize, 320usize, 6.5f32);
    let (centre, start, pitch) = (165.0f32, 130.0f32, 38.0 * 6.5);
    let mut img = lightcraft_raster::Rgb32f::new(w, h);
    for (i, px) in img.data.iter_mut().enumerate() {
        let (x, y) = ((i % w) as f32 + 0.5, (i / w) as f32 + 0.5);
        let t = y - centre;
        let ripple = 0.01 * (((i * 7919) % 1000) as f32 / 500.0 - 1.0);
        let from_edge = 17.5 * k - t.abs();
        let rel = (x - start).rem_euclid(pitch);
        *px = if from_edge < 0.0 {
            [0.004; 3]
        } else if from_edge > 2.0 * k
            && from_edge < 4.0 * k
            && (x - 3.0).rem_euclid(4.75 * k) > 0.975 * k
            && (x - 3.0).rem_euclid(4.75 * k) < 3.775 * k
        {
            [1.4, 1.2, 1.1]
        } else if rel < 36.0 * k && t.abs() < 12.0 * k {
            let q = 0.3 + 0.2 * ((x * 0.1).sin() + (y * 0.07).cos()) + ripple;
            [0.8 * q, 0.45 * q, 0.2 * q]
        } else {
            [0.8 + ripple, 0.45 + ripple, 0.2 + ripple]
        };
    }
    let id = s.active().unwrap();
    let info = lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() };
    s.media.insert_with_info(id, SourceLevel::Preview, std::sync::Arc::new(img), info);
}

#[test]
fn crop_to_frame_holder_declines_where_only_the_picture_method_finds_a_frame() {
    let mut s = Session::with_demo();
    insert_flatbed_scan(&mut s);
    let id = s.active().unwrap();
    let before = s.develop_of(id).unwrap();
    let e = s.execute("crop.toFilmFrame", &json!({"method": "holder"})).unwrap_err().to_string();
    assert!(e.contains("film holder") && e.contains("method tried: holder"), "{e}");
    assert_eq!(s.develop_of(id).unwrap(), before, "a declined frame changes nothing");
    let r = s.execute("crop.toFilmFrame", &json!({"method": "picture"})).unwrap();
    assert_eq!(r["method"], "picture", "{r}");
    assert!(r.get("format").is_none() && r.get("confidence").is_none(), "{r}");
    // auto tries the holder, finds no film structure and reports the picture method
    s.execute("edit.undo", &json!({})).unwrap();
    let r = s.execute("crop.toFilmFrame", &json!({})).unwrap();
    assert_eq!(r["method"], "picture", "{r}");
}

#[test]
fn crop_to_frame_reports_the_holder_method_and_the_picture_method_ignores_the_geometry() {
    let mut s = Session::with_demo();
    insert_35mm_scan(&mut s);
    let r = s.execute("crop.toFilmFrame", &json!({"margin": 0})).unwrap();
    assert_eq!(r["method"], "holder", "{r}");
    assert_eq!(r["format"], "35mm", "{r}");
    assert!(r["confidence"].as_f64().unwrap() >= 0.55, "{r}");
    let g = crop_of(&s);
    // 36 x 24 mm at 6.5 px per mm on a 480 x 320 scan: 0.49 x 0.49 of it
    assert!((g.rect.width() - 234.0 / 480.0).abs() < 0.02 && (g.rect.height() - 156.0 / 320.0).abs() < 0.02, "{g:?}");
    // a format that does not fit is declined by the holder detector
    let e = s.execute("crop.toFilmFrame", &json!({"format": "6x6"})).unwrap_err().to_string();
    assert!(e.contains("format"), "{e}");
    // the picture method does not read the format or the geometry
    // (on this scan the frame is under 30 % of it, which the picture method refuses, whatever the format says)
    let with = s.execute("crop.toFilmFrame", &json!({"method": "picture", "format": "6x6"})).unwrap_err().to_string();
    let without = s.execute("crop.toFilmFrame", &json!({"method": "picture"})).unwrap_err().to_string();
    assert!(with.contains("method tried: picture") && !with.contains("film holder"), "{with}");
    assert_eq!(with, without, "the format is read by the holder method only");
}

#[test]
fn crop_to_frame_takes_a_format_and_a_method_and_validates_them() {
    let mut s = Session::with_demo();
    insert_35mm_scan(&mut s);
    let id = s.active().unwrap();
    let before = s.develop_of(id).unwrap();
    for p in [json!({"format": "8x10"}), json!({"format": 3}), json!({"method": "magic"}), json!({"method": 1})] {
        assert!(s.execute("crop.toFilmFrame", &p).is_err(), "{p}");
    }
    assert_eq!(s.develop_of(id).unwrap(), before);
    for f in ["auto", "35mm"] {
        let r = s.execute("crop.toFilmFrame", &json!({"format": f, "method": "holder"})).unwrap();
        assert_eq!(r["format"], "35mm", "{f}: {r}");
        s.execute("edit.undo", &json!({})).unwrap();
    }
}

/// A blank frame of film base: one colour all over, so the scan has no tonal range to measure.
fn flat_frame() -> Session {
    use crate::media::SourceLevel;
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let img = std::sync::Arc::new(lightcraft_raster::Rgb32f::from_fn(48, 32, |_, _| [0.8, 0.5, 0.3]));
    s.media.insert(id, SourceLevel::Thumb, img.clone());
    s.media.insert(id, SourceLevel::Preview, img);
    s
}

#[test]
fn a_flat_frame_converts_without_a_measurement_and_says_why() {
    let mut s = flat_frame();
    let r = s.execute("develop.negative", &json!({})).unwrap();
    assert_eq!(r["enabled"], true, "{r}");
    assert!(r["notMeasured"].as_str().is_some_and(|w| !w.is_empty()), "{r}");
    assert!(negative(&s).enabled && negative(&s).measured.is_none());
    // a stated measurement, border or balance is still asked for, so it fails
    for p in [json!({"measure": true}), json!({"border": 10}), json!({"balance": "scene"})] {
        assert!(s.execute("develop.negative", &p).is_err(), "{p}");
    }
    // a photo with a measurement reports none missing
    let mut s = Session::with_demo();
    assert!(s.execute("develop.negative", &json!({})).unwrap().get("notMeasured").is_none());
}

#[test]
fn a_flat_frame_can_be_picked_from_without_a_measurement() {
    let mut s = flat_frame();
    let r = s.execute("develop.negativePick", &json!({"x": 0.5, "y": 0.5})).unwrap();
    assert!(r["notMeasured"].as_str().is_some_and(|w| !w.is_empty()), "{r}");
    let n = negative(&s);
    assert!(n.enabled && n.advanced && n.base.is_some() && n.measured.is_none(), "{n:?}");
}

/// The border a measurement was made with stays the photo's: a Measure choice change and Measure Again
/// leave out the same share of each edge, not the default.
#[test]
fn later_measurements_keep_the_stated_border() {
    let mut s = Session::with_demo();
    s.execute("develop.negative", &json!({"border": 20})).unwrap();
    let wide = negative(&s).measured.unwrap();
    s.execute("develop.negative", &json!({"border": 8, "measure": true})).unwrap();
    let default = negative(&s).measured.unwrap();
    assert_ne!(wide, default, "the border changes the area measured");
    s.execute("develop.negative", &json!({"border": 20})).unwrap();

    let r = s.execute("develop.negative", &json!({"balance": "scene"})).unwrap();
    let scene = negative(&s).measured.unwrap();
    assert_eq!(r["border"], json!(20.0));
    s.execute("develop.negative", &json!({"border": 20, "balance": "scene"})).unwrap();
    assert_eq!(scene, negative(&s).measured.unwrap(), "the choice change measured with the stated border");
    s.execute("develop.negative", &json!({"border": 8, "balance": "scene"})).unwrap();
    assert_ne!(scene, negative(&s).measured.unwrap());

    s.execute("develop.negative", &json!({"border": 20, "balance": "neutral"})).unwrap();
    s.execute("develop.negative", &json!({"measure": true})).unwrap();
    assert_eq!(negative(&s).measured, Some(wide), "Measure Again kept the border");
    assert_ne!(negative(&s).measured, Some(default));
    let r = s.execute("develop.negative", &json!({"measure": true})).unwrap();
    assert_eq!(r["border"], json!(20.0));

    // the choice through the generic edit path (panel, merge, presets) keeps it too
    s.execute("develop.merge", &json!({"settings": {"negative": {"measure_neutral": false}}})).unwrap();
    assert_eq!(negative(&s).measure_border, 0.2);
    assert_eq!(negative(&s).measured, Some(scene), "the merge measured with the stated border");
    s.execute("develop.negative", &json!({"border": 20, "balance": "scene"})).unwrap();
    assert_eq!(negative(&s).measured, Some(scene));
}

/// An edit that changes only the border measures again with it, in one undo step, unless it
/// carries a measurement of its own.
#[test]
fn a_border_only_edit_measures_again() {
    let mut s = Session::with_demo();
    s.execute("develop.negative", &json!({"border": 8})).unwrap();
    let old = negative(&s).measured.unwrap();
    s.execute("develop.negative", &json!({"border": 30, "measure": true})).unwrap();
    let wide = negative(&s).measured.unwrap();
    assert_ne!(old, wide, "the border changes the area measured");
    s.execute("develop.negative", &json!({"border": 8, "measure": true})).unwrap();
    assert_eq!(negative(&s).measured, Some(old));

    s.execute("develop.merge", &json!({"settings": {"negative": {"measure_border": 0.3}}})).unwrap();
    assert_eq!(negative(&s).measure_border, 0.3);
    assert_eq!(negative(&s).measured, Some(wide), "the merge measured with the new border");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(negative(&s).measure_border, 0.08, "one undo step restores the border");
    assert_eq!(negative(&s).measured, Some(old), "and the measurement");
    s.execute("develop.merge", &json!({"settings": {"negative": {"measure_border": 0.3}}})).unwrap();

    // a merge that carries its own measurement keeps it
    s.execute("develop.negative", &json!({"border": 8, "measure": true})).unwrap();
    s.execute("develop.merge", &json!({"settings": {"negative": {"measure_border": 0.3, "measured": wide}}})).unwrap();
    assert_eq!(negative(&s).measured, Some(wide));
    assert_ne!(Some(wide), Some(old));
}

// ---- converting and measuring a selection

const BASE: [f32; 3] = [0.6, 0.35, 0.15];

/// The scan of a gray patch every frame of a synthetic roll has in its middle: the same film, the same light.
fn patch() -> [f32; 3] {
    let e = (0.5f32 * lightcraft_pipeline::negative::film::RANGE_STOPS).exp2();
    BASE.map(|b| lightcraft_pipeline::negative::film::film::transmittance(e, b))
}

/// A frame of a roll: a ramp of scene exposures across the width, `off` stops brighter in the scene than the first
/// frame's, with the common gray patch in the middle.
fn roll_frame(off: f32) -> lightcraft_raster::Rgb32f {
    roll_frame_sized(off, 96, 64)
}

/// [`roll_frame`] at `w` x `h` pixels.
fn roll_frame_sized(off: f32, w: usize, h: usize) -> lightcraft_raster::Rgb32f {
    let p = patch();
    lightcraft_raster::Rgb32f::from_fn(w, h, |x, y| {
        if x.abs_diff(w / 2) < w * 6 / 96 && y.abs_diff(h / 2) < h * 6 / 64 {
            return p;
        }
        let e = (x as f32 / (w - 1) as f32 * lightcraft_pipeline::negative::film::RANGE_STOPS + off).exp2();
        BASE.map(|b| lightcraft_pipeline::negative::film::film::transmittance(e, b))
    })
}

/// A demo session whose first photos have the scans `frames`; their ids.
fn roll(frames: Vec<lightcraft_raster::Rgb32f>) -> (Session, Vec<u64>) {
    use crate::media::SourceLevel;
    let mut s = Session::with_demo();
    let ids: Vec<u64> = s.visible_cloned().iter().map(|p| p.0).take(frames.len()).collect();
    assert_eq!(ids.len(), frames.len(), "the demo has enough photos");
    let info = lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() };
    for (id, img) in ids.iter().zip(frames) {
        let img = std::sync::Arc::new(img);
        s.media.insert_with_info(crate::PhotoId(*id), SourceLevel::Thumb, img.clone(), info.clone());
        s.media.insert_with_info(crate::PhotoId(*id), SourceLevel::Preview, img, info.clone());
    }
    s.execute("library.select", &json!({"ids": ids, "active": ids[0]})).unwrap();
    (s, ids)
}

fn negative_of(s: &Session, id: u64) -> lightcraft_develop::Negative {
    s.develop_of(crate::PhotoId(id)).unwrap().negative.clone()
}

fn measured(s: &Session, id: u64) -> lightcraft_develop::NegativeMeasurement {
    negative_of(s, id).measured.expect("a measurement")
}

/// A batch is refused while a slider drag is open on one of its photos: nothing changes, and cancelling the drag
/// brings the photo back to its settings from before it.
#[test]
fn a_batch_is_refused_during_a_live_drag_on_one_of_its_photos() {
    for cmd in ["develop.negative", "develop.negativeRoll"] {
        let (mut s, ids) = roll(vec![roll_frame(0.0), roll_frame(1.5)]);
        let settings = |s: &Session, id: u64| s.develop_of(crate::PhotoId(id)).unwrap();
        let before = (settings(&s, ids[0]), settings(&s, ids[1]));
        s.execute("develop.beginInteraction", &json!({"label": "Exposure"})).unwrap();
        s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.25})).unwrap();
        let (during, undo) = (settings(&s, ids[0]), s.undo.len());
        assert!(during != before.0, "the drag previews");
        let e = s.execute(cmd, &json!({"photos": ids})).unwrap_err();
        assert!(e.to_string().contains("slider drag"), "{cmd}: {e}");
        assert!(settings(&s, ids[0]) == during && settings(&s, ids[1]) == before.1, "{cmd}: nothing changed");
        assert_eq!(s.undo.len(), undo, "{cmd}: no undo step");
        assert!(s.interaction.is_some(), "{cmd}: the drag is still open");
        s.execute("develop.cancelInteraction", &json!({})).unwrap();
        assert!(settings(&s, ids[0]) == before.0, "{cmd}: cancelling brings the photo back");
    }
}

#[test]
fn a_selection_converts_with_each_frames_own_measurement_in_one_undo_step() {
    let (mut s, ids) = roll(vec![roll_frame(0.0), roll_frame(1.5), roll_frame(-1.5)]);
    // what each frame measures when it is converted alone
    let alone: Vec<_> = ids
        .iter()
        .map(|id| {
            s.execute("library.select", &json!({"ids": [id], "active": id})).unwrap();
            s.execute("develop.negative", &json!({})).unwrap();
            let m = measured(&s, *id);
            s.execute("edit.undo", &json!({})).unwrap();
            m
        })
        .collect();
    s.execute("library.select", &json!({"ids": ids, "active": ids[0]})).unwrap();
    let r = s.execute("develop.negative", &json!({"photos": ids, "preset": "Portra 400"})).unwrap();
    assert_eq!(r["photos"].as_array().map(Vec::len), Some(3), "{r}");
    assert!(r.get("notMeasured").is_none(), "{r}");
    for (id, own) in ids.iter().zip(&alone) {
        let n = negative_of(&s, *id);
        assert!(n.enabled && n.preset == "Portra 400", "{n:?}");
        assert_eq!(n.measured.as_ref(), Some(own), "frame {id} is measured on its own scan");
    }
    assert!(alone[0] != alone[1] && alone[1] != alone[2], "the scans measure differently");
    // one step takes back all three
    s.execute("edit.undo", &json!({})).unwrap();
    for id in &ids {
        assert_eq!(negative_of(&s, *id), lightcraft_develop::Negative::default());
    }
}

#[test]
fn a_flat_frame_in_the_selection_is_listed_and_still_converts() {
    let flat = lightcraft_raster::Rgb32f::from_fn(96, 64, |_, _| [0.8, 0.5, 0.3]);
    let (mut s, ids) = roll(vec![roll_frame(0.0), flat, roll_frame(1.0)]);
    let r = s.execute("develop.negative", &json!({"photos": ids})).unwrap();
    let listed: Vec<u64> = r["notMeasured"].as_array().unwrap().iter().map(|e| e["id"].as_u64().unwrap()).collect();
    assert_eq!(listed, [ids[1]], "{r}");
    assert!(r["notMeasured"][0]["reason"].as_str().is_some_and(|w| !w.is_empty()), "{r}");
    let n = negative_of(&s, ids[1]);
    assert!(n.enabled && n.measured.is_none(), "{n:?}");
    assert!(negative_of(&s, ids[0]).measured.is_some() && negative_of(&s, ids[2]).measured.is_some());
    // a stated measurement that fails is an error and changes nothing, as for one photo
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.execute("develop.negative", &json!({"photos": ids, "measure": true})).is_err());
    assert!(!negative_of(&s, ids[0]).enabled, "nothing changed");
}

#[test]
fn one_photo_in_photos_keeps_the_single_photo_result() {
    let (mut s, ids) = roll(vec![roll_frame(0.0), roll_frame(1.0)]);
    let r = s.execute("develop.negative", &json!({"photos": [ids[1]]})).unwrap();
    assert!(r.get("photos").is_none() && r["enabled"] == true, "{r}");
    assert!(negative_of(&s, ids[1]).enabled && !negative_of(&s, ids[0]).enabled);
    assert!(s.execute("develop.negative", &json!({"photos": []})).is_err());
    assert!(s.execute("develop.negative", &json!({"photos": [999_999_999]})).is_err());
    assert!(s.execute("develop.negative", &json!({"photos": "all"})).is_err());
}

/// A named list of one photo converts that photo only: Auto Sync does not carry its measurement to the other
/// selected photos, which keep their own.
#[test]
fn a_list_of_one_photo_does_not_sync_its_measurement_to_the_selection() {
    let (mut s, ids) = roll(vec![roll_frame(0.0), roll_frame(1.5)]);
    s.execute("library.select", &json!({"ids": [ids[1]], "active": ids[1]})).unwrap();
    s.execute("develop.negative", &json!({})).unwrap();
    let own = measured(&s, ids[1]);
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    s.execute("library.select", &json!({"ids": ids, "active": ids[0]})).unwrap();
    let r = s.execute("develop.negative", &json!({"photos": [ids[0]]})).unwrap();
    assert!(r.get("photos").is_none() && r["enabled"] == true, "{r}");
    assert!(negative_of(&s, ids[0]).enabled && negative_of(&s, ids[0]).measured.is_some());
    assert_eq!(measured(&s, ids[1]), own, "the other photo keeps its measurement");
    assert_ne!(measured(&s, ids[0]), own, "the scans measure differently");
}

/// A frame converted and then given a conversion with `exposure` from frame `from`, copied as `groups`.
fn copy_from(s: &mut Session, from: u64, groups: serde_json::Value) {
    s.execute("library.select", &json!({"ids": [from], "active": from})).unwrap();
    s.execute("develop.negative", &json!({"preset": "Gold 200"})).unwrap();
    s.execute("develop.set", &json!({"control": "negative.exposure", "value": 1.5})).unwrap();
    s.execute("develop.copy", &json!({"groups": groups})).unwrap();
}

#[test]
fn pasting_the_conversion_without_the_measurement_keeps_each_frames_own() {
    let (mut s, ids) = roll(vec![roll_frame(0.0), roll_frame(1.5), roll_frame(-1.5)]);
    // the target has its own measurement and another preset
    s.execute("library.select", &json!({"ids": [ids[1]], "active": ids[1]})).unwrap();
    s.execute("develop.negative", &json!({"preset": "Portra 400"})).unwrap();
    let own = measured(&s, ids[1]);
    copy_from(&mut s, ids[0], json!(["convertNegative"]));
    assert_ne!(measured(&s, ids[0]), own);
    s.execute("library.select", &json!({"ids": [ids[1]], "active": ids[1]})).unwrap();
    let r = s.execute("develop.paste", &json!({})).unwrap();
    assert!(r.get("notMeasured").is_none(), "{r}");
    let n = negative_of(&s, ids[1]);
    assert_eq!((n.preset.as_str(), n.exposure), ("Gold 200", 1.5), "the conversion came over");
    assert_eq!(n.measured, Some(own), "the measurement stayed");
    // a target with no measurement is measured on its own scan
    s.execute("library.select", &json!({"ids": [ids[2]], "active": ids[2]})).unwrap();
    s.execute("develop.paste", &json!({})).unwrap();
    let n = negative_of(&s, ids[2]);
    assert!(n.enabled && n.preset == "Gold 200", "{n:?}");
    let m = n.measured.expect("measured when pasted");
    assert!(m != measured(&s, ids[0]) && m != measured(&s, ids[1]), "on its own scan, not the source's");
}

#[test]
fn a_pasted_conversion_that_cannot_be_measured_is_listed_and_still_converts() {
    let flat = lightcraft_raster::Rgb32f::from_fn(96, 64, |_, _| [0.8, 0.5, 0.3]);
    let (mut s, ids) = roll(vec![roll_frame(0.0), flat]);
    copy_from(&mut s, ids[0], json!(["convertNegative"]));
    s.execute("library.select", &json!({"ids": [ids[1]], "active": ids[1]})).unwrap();
    let r = s.execute("develop.paste", &json!({})).unwrap();
    assert_eq!(r["notMeasured"][0]["id"], json!(ids[1]), "{r}");
    let n = negative_of(&s, ids[1]);
    assert!(n.enabled && n.measured.is_none(), "{n:?}");
}

/// [`roll_frame_sized`] with fine grain of another colour, which a smaller level averages before the conversion and a
/// larger one after it: each level, and each source in memory, gives its own Auto white balance.
fn grainy(off: f32, w: usize, h: usize) -> std::sync::Arc<lightcraft_raster::Rgb32f> {
    let mut scan = roll_frame_sized(off, w, h);
    for (i, px) in scan.data.iter_mut().enumerate() {
        if (i % w + i / w) % 2 == 1 {
            px[2] *= 0.25;
        }
    }
    std::sync::Arc::new(scan)
}

/// The paste of the clipboard onto the selection as the app runs it: planned, read on a worker, `meanwhile` done, then
/// written.
fn paste_on_a_worker(s: &mut Session, meanwhile: impl FnOnce(&mut Session)) -> serde_json::Value {
    let plan = crate::cmd::paste::PastePlan::new(s, "develop.paste", &json!({})).unwrap();
    assert!(plan.frames() > 0, "the paste measures");
    let run = plan.run(&std::sync::atomic::AtomicBool::new(false), &|_, _| {}).unwrap();
    meanwhile(s);
    s.execute_fn("develop.paste", |s| run.apply(s)).unwrap()
}

/// A measuring paste gives a target on Auto white balance the Auto [`Session::refresh_auto_wb`] gives it, whatever is in
/// memory when the paste is planned: a thumbnail-level source of its own (read before the scan, which is larger), only the
/// scan, only a full-size source, or nothing (the file, here the demo scene). That holds for a target that was on Auto
/// and for one the paste puts on Auto. The worker reads it: the write reads nothing, so a thumbnail that is in memory by
/// then (another Auto) changes nothing.
#[test]
fn a_measuring_paste_reads_auto_white_balance_where_refresh_auto_wb_reads_it() {
    use crate::media::SourceLevel::{Full, Preview, Thumb};
    let info = lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() };
    let in_memory = [
        ("a thumbnail of its own and the scan", vec![(Thumb, grainy(-1.0, 480, 320)), (Preview, grainy(1.5, 1500, 1000))]),
        ("only the scan", vec![(Preview, grainy(1.5, 1500, 1000))]),
        ("only a full-size source", vec![(Full, grainy(0.5, 3000, 2000))]),
        ("nothing", vec![]),
    ];
    for (case, cached) in in_memory {
        for brings_auto in [false, true] {
            let (mut s, ids) = roll(vec![roll_frame(0.0)]);
            let target = crate::PhotoId(s.visible_cloned().iter().map(|p| p.0).nth(1).unwrap());
            let put = |s: &mut Session, what: &[(crate::media::SourceLevel, std::sync::Arc<lightcraft_raster::Rgb32f>)]| {
                s.media.forget(target);
                for (level, img) in what {
                    s.media.insert_with_info(target, *level, img.clone(), info.clone());
                }
            };
            let groups = if brings_auto {
                s.execute("library.select", &json!({"ids": [ids[0]], "active": ids[0]})).unwrap();
                s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
                json!(["convertNegative", "whiteBalance"])
            } else {
                s.execute("library.select", &json!({"ids": [target.0], "active": target.0})).unwrap();
                s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
                json!(["convertNegative"])
            };
            copy_from(&mut s, ids[0], groups);
            put(&mut s, &cached);
            s.execute("library.select", &json!({"ids": [target.0], "active": target.0})).unwrap();
            let before = s.develop_of(target).unwrap();
            assert_eq!(before.wb.mode == lightcraft_develop::WbMode::Auto, !brings_auto, "{case}");
            // (a thumbnail of other pixels in memory by the time the paste is written)
            let decoy = grainy(3.0, 480, 320);
            let r = paste_on_a_worker(&mut s, |s| put(s, &[(Thumb, decoy.clone())]));
            assert!(r.get("autoWbKept").is_none(), "{case}: {r}");
            let pasted = s.develop_of(target).unwrap();
            assert!(pasted.negative.enabled && pasted.wb.mode == lightcraft_develop::WbMode::Auto, "{case}");
            // the photo's own Auto, with what was in memory when the paste was planned
            put(&mut s, &cached);
            let mut own = (*pasted).clone();
            s.refresh_auto_wb(target, &before, &mut own).unwrap();
            assert_eq!((pasted.wb.temp, pasted.wb.tint), (own.wb.temp, own.wb.tint), "{case}, brings Auto: {brings_auto}");
            // (a read at the write would have given another one)
            put(&mut s, &[(Thumb, decoy.clone())]);
            let mut late = (*pasted).clone();
            s.refresh_auto_wb(target, &before, &mut late).unwrap();
            assert_ne!((late.wb.temp, late.wb.tint), (own.wb.temp, own.wb.tint), "{case}");
        }
    }
}

/// A target of a measuring paste that keeps its own measurement, on Auto, whose conversion the paste changes, needs a
/// new Auto too: the worker reads it with the others, from where [`Session::refresh_auto_wb`] reads it, and the write
/// reads nothing.
#[test]
fn a_measuring_paste_reads_the_auto_of_a_target_that_keeps_its_measurement_on_the_worker() {
    let (mut s, ids) = roll(vec![roll_frame(0.0), roll_frame(1.5), roll_frame(-1.5)]);
    let kept = crate::PhotoId(ids[2]);
    s.execute("library.select", &json!({"ids": [ids[2]], "active": ids[2]})).unwrap();
    s.execute("develop.negative", &json!({"preset": "Gold 200"})).unwrap();
    s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
    let measurement = measured(&s, ids[2]);
    copy_from(&mut s, ids[0], json!(["convertNegative"]));
    s.execute("library.select", &json!({"ids": [ids[1], ids[2]], "active": ids[1]})).unwrap();
    let before = s.develop_of(kept).unwrap();
    let info = lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() };
    // (as `roll` put it in memory)
    let thumb = std::sync::Arc::new(roll_frame(-1.5));
    let decoy = grainy(3.0, 96, 64);
    let r = paste_on_a_worker(&mut s, |s| s.media.insert_with_info(kept, crate::media::SourceLevel::Thumb, decoy.clone(), info.clone()));
    assert!(r.get("autoWbKept").is_none(), "{r}");
    let pasted = s.develop_of(kept).unwrap();
    assert_eq!(pasted.negative.measured.as_ref(), Some(&measurement), "the target keeps its measurement");
    assert_ne!(pasted.negative.exposure, before.negative.exposure, "the paste changes its conversion");
    s.media.insert_with_info(kept, crate::media::SourceLevel::Thumb, thumb, info.clone());
    let mut own = (*pasted).clone();
    s.refresh_auto_wb(kept, &before, &mut own).unwrap();
    assert_eq!((pasted.wb.temp, pasted.wb.tint), (own.wb.temp, own.wb.tint));
    assert_ne!((pasted.wb.temp, pasted.wb.tint), (before.wb.temp, before.wb.tint), "a new Auto");
}

/// A TIFF (or JPEG) of a negative, imported from a file.
fn tiff_negative(dir: &std::path::Path, name: &str, off: f32) -> std::path::PathBuf {
    use lightcraft_codecs::{EncodeImage, EncodeMeta, Samples, TiffCompression, encode_tiff};
    let img = grainy(off, 1200, 800);
    let px: Vec<u8> = img.data.iter().flat_map(|p| p.map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8)).collect();
    let bytes = encode_tiff(&EncodeImage::new(1200, 800, 3, Samples::U8(&px)), TiffCompression::Deflate, &EncodeMeta::default()).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

/// Two TIFF negatives imported, the first converted and copied without its measurement, the second (the target) on
/// Auto, selected, with nothing of it in memory → (the session, the target, its file).
fn tiff_paste(tag: &str) -> (Session, crate::PhotoId, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("lc-negative-paste-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let paths = [tiff_negative(&dir, "a.tif", 0.0), tiff_negative(&dir, "b.tif", 1.5)];
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>()})).unwrap();
    let id = |i: usize| r["imported"][i].as_u64().unwrap_or_else(|| panic!("not imported: {r}"));
    let (from, target) = (id(0), crate::PhotoId(id(1)));
    s.execute("library.select", &json!({"ids": [target.0], "active": target.0})).unwrap();
    s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
    copy_from(&mut s, from, json!(["convertNegative"]));
    s.execute("library.select", &json!({"ids": [target.0], "active": target.0})).unwrap();
    s.media.forget(target);
    let [_, file] = paths;
    (s, target, file)
}

/// A TIFF scan gets the Auto [`Session::refresh_auto_wb`] reads from its file, and a change of the camera profiles
/// while it is read does not refuse the paste: a TIFF is developed with none.
#[test]
fn a_measuring_paste_of_a_tiff_reads_its_auto_from_the_file_and_ignores_the_camera_profiles() {
    let (mut s, target, _) = tiff_paste("tiff");
    let before = s.develop_of(target).unwrap();
    let plan = crate::cmd::paste::PastePlan::new(&mut s, "develop.paste", &json!({})).unwrap();
    let run = plan.run(&std::sync::atomic::AtomicBool::new(false), &|_, _| {}).unwrap();
    let decoy = grainy(3.0, 480, 320);
    s.media.insert_with_info(target, crate::media::SourceLevel::Thumb, decoy, lightcraft_pipeline::SourceInfo::default());
    let r = s.execute_fn("develop.paste", |s| run.with_other_profiles().apply(s)).unwrap();
    assert!(r.get("autoWbKept").is_none(), "{r}");
    let pasted = s.develop_of(target).unwrap();
    assert!(pasted.negative.measured.is_some(), "measured, and written");
    s.media.forget(target);
    let mut own = (*pasted).clone();
    s.refresh_auto_wb(target, &before, &mut own).unwrap();
    assert_eq!((pasted.wb.temp, pasted.wb.tint), (own.wb.temp, own.wb.tint));
}

/// A target whose pixels did not load on the worker keeps its white balance and is named in `autoWbKept`, as when a
/// commit's own read fails; the write does not read it again on the session's thread (here the file is back by then).
#[test]
fn a_target_whose_auto_read_failed_on_the_worker_is_not_read_again_at_the_write() {
    let (mut s, target, file) = tiff_paste("gone");
    let before = s.develop_of(target).unwrap();
    let bytes = std::fs::read(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    let plan = crate::cmd::paste::PastePlan::new(&mut s, "develop.paste", &json!({})).unwrap();
    let run = plan.run(&std::sync::atomic::AtomicBool::new(false), &|_, _| {}).unwrap();
    std::fs::write(&file, bytes).unwrap();
    let r = s.execute_fn("develop.paste", |s| run.apply(s)).unwrap();
    assert_eq!(r["autoWbKept"], json!([target.0]), "{r}");
    assert_eq!(r["notMeasured"][0]["id"], json!(target.0), "{r}");
    let pasted = s.develop_of(target).unwrap();
    assert!(pasted.negative.enabled);
    assert_eq!(pasted.wb, before.wb, "its white balance is kept");
}

/// A change of the camera profiles between the reading of the scans and the write refuses the paste: the scans were
/// measured in colours the photos have only with the profiles there were. Nothing is written.
#[test]
fn a_paste_is_refused_when_the_camera_profiles_change_before_it_is_written() {
    use crate::cmd::paste::PastePlan;
    let (mut s, ids) = roll(vec![roll_frame(0.0), roll_frame(1.5)]);
    copy_from(&mut s, ids[0], json!(["convertNegative"]));
    s.execute("library.select", &json!({"ids": [ids[1]], "active": ids[1]})).unwrap();
    let before = s.develop_of(crate::PhotoId(ids[1])).unwrap();
    let plan = PastePlan::new(&mut s, "develop.paste", &json!({})).unwrap();
    assert_eq!(plan.frames(), 1);
    let never = std::sync::atomic::AtomicBool::new(false);
    let run = plan.run(&never, &|_, _| {}).unwrap();
    let commits = s.commits();
    let e = s.execute_fn("develop.paste", |s| run.with_other_profiles().apply(s)).unwrap_err();
    assert!(e.to_string().contains("camera profiles changed"), "{e}");
    assert_eq!(s.develop_of(crate::PhotoId(ids[1])).unwrap(), before, "nothing is pasted");
    assert_eq!(s.commits(), commits);
    // (the same paste with the profiles there were is written)
    let run = PastePlan::new(&mut s, "develop.paste", &json!({})).unwrap().run(&never, &|_, _| {}).unwrap();
    s.execute_fn("develop.paste", |s| run.apply(s)).unwrap();
    assert!(negative_of(&s, ids[1]).measured.is_some());
}

/// A paste, Paste from Previous or Sync that brings a conversion without its measurement and an Upright correction gives
/// the same settings from the background (planned, read on a worker, written) as in place: the conversion is measured on
/// each target's own scan, and the correction moves into a virtual copy turned a quarter right turned with it.
#[test]
fn a_measuring_paste_with_an_upright_writes_the_same_from_the_background_as_in_place() {
    use crate::cmd::paste::PastePlan;
    use lightcraft_geom::{Homography, Orientation};
    let h = Homography([1.0, 0.02, 3.0, -0.01, 1.0, 2.0, 0.0001, 0.0002, 1.0]);
    let pasted = |command: &str, background: bool| {
        let (mut s, ids) = roll(vec![roll_frame(0.0), roll_frame(1.5)]);
        let (from, other) = (crate::PhotoId(ids[0]), crate::PhotoId(ids[1]));
        // a virtual copy of the source, turned, with a scan of its own in memory
        s.execute("library.select", &json!({"ids": [from.0], "active": from.0})).unwrap();
        let copy = crate::PhotoId(s.execute("photo.virtualCopy", &json!({})).unwrap()["ids"][0].as_u64().unwrap());
        let info = lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() };
        let scan = std::sync::Arc::new(roll_frame(-1.5));
        s.execute("library.select", &json!({"ids": [copy.0], "active": copy.0})).unwrap();
        s.execute("photo.rotateRight", &json!({})).unwrap();
        for level in [crate::media::SourceLevel::Thumb, crate::media::SourceLevel::Preview] {
            s.media.insert_with_info(copy, level, scan.clone(), info.clone());
        }
        // the source: an Upright correction and a conversion, both copied without the measurement
        s.execute("library.select", &json!({"ids": [from.0], "active": from.0})).unwrap();
        s.execute("develop.merge", &json!({"settings": {"geometry": {"upright": "full", "upright_transform": h}}})).unwrap();
        let groups = json!(["convertNegative", "geometry"]);
        copy_from(&mut s, from.0, groups.clone());
        let targets = [copy, other];
        let params = json!({"groups": groups});
        match command {
            "develop.sync" => s.selection = crate::Selection { ids: vec![from, copy, other], active: Some(from) },
            "develop.pastePrevious" => {
                s.execute("library.select", &json!({"ids": [from.0], "active": from.0})).unwrap();
                s.execute("library.select", &json!({"ids": [copy.0, other.0], "active": copy.0})).unwrap();
            }
            _ => {
                s.execute("library.select", &json!({"ids": [copy.0, other.0], "active": copy.0})).unwrap();
            }
        }
        let r = if background {
            let plan = PastePlan::new(&mut s, command, &params).unwrap();
            assert_eq!(plan.frames(), 2, "{command}: the paste measures both targets");
            let run = plan.run(&std::sync::atomic::AtomicBool::new(false), &|_, _| {}).unwrap();
            s.execute_fn(command, |s| run.apply(s)).unwrap()
        } else {
            s.execute(command, &params).unwrap()
        };
        assert!(r.get("notMeasured").is_none(), "{command}: {r}");
        let source = s.develop_of(from).unwrap();
        let after: Vec<_> = targets.iter().map(|id| (*s.develop_of(*id).unwrap()).clone()).collect();
        (source, after)
    };
    for command in ["develop.paste", "develop.pastePrevious", "develop.sync"] {
        let (source, here) = pasted(command, false);
        let (_, background) = pasted(command, true);
        assert_eq!(background, here, "{command}: the background writes what the paste in place writes");
        let [copy, other] = [&here[0], &here[1]];
        assert_eq!(source.orientation, Orientation::Normal);
        assert_ne!(copy.orientation, source.orientation, "the copy is turned");
        let turned = lightcraft_pipeline::upright::turned(&h, source.orientation.inverse().then(copy.orientation));
        assert_eq!(copy.geometry.upright_transform, Some(turned), "{command}: the same file's correction, turned");
        assert_ne!(turned, h);
        assert_eq!(
            (other.geometry.upright, other.geometry.upright_transform),
            (source.geometry.upright, None),
            "{command}: another file solves its own"
        );
        for d in [copy, other] {
            assert!(d.negative.enabled && d.negative.measured.is_some(), "{command}: measured on its own scan");
            assert_ne!(d.negative.measured, source.negative.measured, "{command}: not the source's measurement");
        }
    }
}

/// A change of the camera profiles after the plan, before the worker loads what the plan found in memory, makes every
/// raw read stale: the worker refuses each. The run still depended on the profiles, so the write is refused as when the
/// change lands after the reads: for a paste whose scans are raws, for one whose only raw read is a target's Auto
/// (its scans are rendered sources), for Convert Negative and for a Roll. Nothing is written.
#[test]
fn a_stale_raw_read_refuses_the_paste_the_conversion_and_the_roll() {
    use crate::cmd::negative::{ConvertPlan, RollPlan};
    use crate::cmd::paste::PastePlan;
    let never = std::sync::atomic::AtomicBool::new(false);
    let refused = |e: crate::EngineError, case: &str| {
        let e = e.to_string();
        assert!(e.contains("the camera profiles changed while the frames were read"), "{case}: {e}");
    };
    // a paste whose scan is a raw in memory
    let (mut s, ids) = roll(vec![roll_frame(0.0), roll_frame(1.5)]);
    copy_from(&mut s, ids[0], json!(["convertNegative"]));
    s.execute("library.select", &json!({"ids": [ids[1]], "active": ids[1]})).unwrap();
    let (before, commits) = (s.develop_of(crate::PhotoId(ids[1])).unwrap(), s.commits());
    let plan = PastePlan::new(&mut s, "develop.paste", &json!({})).unwrap();
    assert_eq!(plan.frames(), 1);
    let run = plan.with_profiles_moved().run(&never, &|_, _| {}).unwrap();
    refused(s.execute_fn("develop.paste", |s| run.apply(s)).unwrap_err(), "a raw scan");
    assert_eq!((s.develop_of(crate::PhotoId(ids[1])).unwrap(), s.commits()), (before, commits), "nothing is pasted");
    // a paste whose scan is a rendered source, and whose one raw read is the Auto of a target that keeps its measurement
    let (mut s, ids) = roll(vec![roll_frame(0.0), roll_frame(1.5), roll_frame(-1.5)]);
    let kept = crate::PhotoId(ids[2]);
    s.execute("library.select", &json!({"ids": [ids[2]], "active": ids[2]})).unwrap();
    s.execute("develop.negative", &json!({"preset": "Gold 200"})).unwrap();
    s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
    copy_from(&mut s, ids[0], json!(["convertNegative"]));
    let rendered = lightcraft_pipeline::SourceInfo { raw: false, ..Default::default() };
    s.media.forget(crate::PhotoId(ids[1]));
    for level in [crate::media::SourceLevel::Thumb, crate::media::SourceLevel::Preview] {
        s.media.insert_with_info(crate::PhotoId(ids[1]), level, std::sync::Arc::new(roll_frame(1.5)), rendered.clone());
    }
    s.execute("library.select", &json!({"ids": [ids[1], ids[2]], "active": ids[1]})).unwrap();
    let (before, commits) = (s.develop_of(kept).unwrap(), s.commits());
    let plan = PastePlan::new(&mut s, "develop.paste", &json!({})).unwrap();
    assert_eq!(plan.frames(), 1, "the rendered scan of the one target to measure");
    let run = plan.with_profiles_moved().run(&never, &|_, _| {}).unwrap();
    refused(s.execute_fn("develop.paste", |s| run.apply(s)).unwrap_err(), "a raw Auto read");
    assert_eq!((s.develop_of(kept).unwrap(), s.commits()), (before, commits), "nothing is pasted");
    // (with the profiles there were, the same paste is written)
    let run = PastePlan::new(&mut s, "develop.paste", &json!({})).unwrap().run(&never, &|_, _| {}).unwrap();
    s.execute_fn("develop.paste", |s| run.apply(s)).unwrap();
    assert!(negative_of(&s, ids[1]).measured.is_some());
    // Convert Negative of several photos and a Roll, their scans raws in memory
    for roll_of in [false, true] {
        let (mut s, ids) = roll(vec![roll_frame(0.0), roll_frame(1.0)]);
        let commits = s.commits();
        let e = if roll_of {
            let run = RollPlan::new(&mut s, &json!({"photos": ids})).unwrap().with_profiles_moved().run(&never, &|_, _| {}).unwrap();
            run.apply(&mut s).unwrap_err()
        } else {
            let run = ConvertPlan::new(&mut s, &json!({"photos": ids})).unwrap().with_profiles_moved().run(&never, &|_, _| {}).unwrap();
            run.apply(&mut s).unwrap_err()
        };
        refused(e, if roll_of { "a roll" } else { "a conversion" });
        assert_eq!(s.commits(), commits, "roll {roll_of}: nothing is written");
        assert!(ids.iter().all(|id| !negative_of(&s, *id).enabled), "roll {roll_of}");
    }
}

/// A paste measures the file a photo has: when the photo's file content changes at the same path before the paste
/// is written (a reload of a file changed on disk), the measurement is of other bytes, and nothing is written.
#[test]
fn a_paste_is_refused_when_a_photos_file_changes_before_it_is_written() {
    use crate::cmd::paste::PastePlan;
    let (mut s, ids) = roll(vec![roll_frame(0.0), roll_frame(1.5)]);
    copy_from(&mut s, ids[0], json!(["convertNegative"]));
    let target = crate::PhotoId(ids[1]);
    s.execute("library.select", &json!({"ids": [ids[1]], "active": ids[1]})).unwrap();
    let before = s.develop_of(target).unwrap();
    let plan = PastePlan::new(&mut s, "develop.paste", &json!({})).unwrap();
    assert_eq!(plan.frames(), 1);
    let never = std::sync::atomic::AtomicBool::new(false);
    let run = plan.run(&never, &|_, _| {}).unwrap();
    let p = s.catalog.photo(target).unwrap().clone();
    let source = p.source.clone();
    let changed = Some(format!("{}-changed", p.content_hash.clone().unwrap_or_default()));
    s.catalog
        .apply(lightcraft_catalog::Op::SetContent {
            id: target,
            width: p.width,
            height: p.height,
            file_size: p.file_size,
            content_hash: changed,
            preview_only: p.preview_only.clone(),
            preview_checked: p.preview_checked.clone(),
        })
        .unwrap();
    assert_eq!(s.catalog.photo(target).unwrap().source, source, "the same path");
    let commits = s.commits();
    let e = s.execute_fn("develop.paste", |s| run.apply(s)).unwrap_err();
    assert!(e.to_string().contains("its file changed"), "{e}");
    assert_eq!(s.develop_of(target).unwrap(), before, "nothing is pasted");
    assert_eq!(s.commits(), commits);
    // (planned again, with the file it has now, the paste is written)
    let run = PastePlan::new(&mut s, "develop.paste", &json!({})).unwrap().run(&never, &|_, _| {}).unwrap();
    s.execute_fn("develop.paste", |s| run.apply(s)).unwrap();
    assert!(negative_of(&s, ids[1]).measured.is_some());
}

/// Pasting again the conversion an unmeasured photo on Auto already has (its frame is flat, so it stays unmeasured)
/// leaves its settings as they are: the paste reads the scan, but the photo needs no new Auto, so its stored Auto stays.
/// (A carry of a photo's own settings is still recorded as a step, as any paste of unchanged settings is.)
#[test]
fn pasting_the_same_conversion_again_onto_an_unmeasured_photo_on_auto_changes_nothing() {
    use crate::cmd::paste::PastePlan;
    use crate::media::SourceLevel;
    let (mut s, ids) = roll(vec![roll_frame(0.0)]);
    let target = crate::PhotoId(s.visible_cloned().iter().map(|p| p.0).nth(1).unwrap());
    let info = lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() };
    // a flat scan, and a thumbnail whose Auto is not the scan's (so a new Auto from the scan would show)
    let flat = std::sync::Arc::new(lightcraft_raster::Rgb32f::from_fn(900, 600, |_, _| [0.8, 0.5, 0.3]));
    s.media.insert_with_info(target, SourceLevel::Thumb, std::sync::Arc::new(roll_frame(0.0)), info.clone());
    s.media.insert_with_info(target, SourceLevel::Preview, flat, info);
    copy_from(&mut s, ids[0], json!(["convertNegative"]));
    s.execute("library.select", &json!({"ids": [target.0], "active": target.0})).unwrap();
    s.execute("develop.paste", &json!({})).unwrap();
    // its Auto worked out again, from its thumbnail
    s.execute("develop.wb", &json!({"mode": "asShot"})).unwrap();
    s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
    let settled = s.develop_of(target).unwrap();
    assert!(settled.negative.enabled && settled.negative.measured.is_none() && settled.wb.mode == lightcraft_develop::WbMode::Auto);
    let plan = PastePlan::new(&mut s, "develop.paste", &json!({})).unwrap();
    assert_eq!(plan.frames(), 1, "the scan is read to measure it");
    let run = plan.run(&std::sync::atomic::AtomicBool::new(false), &|_, _| {}).unwrap();
    let r = s.execute_fn("develop.paste", |s| run.apply(s)).unwrap();
    assert_eq!(s.develop_of(target).unwrap(), settled, "the stored Auto stays: {r}");
}

#[test]
fn a_saved_selection_naming_the_old_group_still_carries_both() {
    let (mut s, ids) = roll(vec![roll_frame(0.0), roll_frame(1.5)]);
    s.execute("library.select", &json!({"ids": [ids[1]], "active": ids[1]})).unwrap();
    s.execute("develop.negative", &json!({"preset": "Portra 400"})).unwrap();
    copy_from(&mut s, ids[0], json!(["negative"]));
    let r = s.execute("develop.copy", &json!({"groups": ["negative"]})).unwrap();
    assert_eq!(r["groups"], json!(["convertNegative", "negativeMeasurement"]), "{r}");
    s.execute("library.select", &json!({"ids": [ids[1]], "active": ids[1]})).unwrap();
    s.execute("develop.paste", &json!({})).unwrap();
    let (from, to) = (negative_of(&s, ids[0]), negative_of(&s, ids[1]));
    assert_eq!((to.preset.as_str(), &to.measured), ("Gold 200", &from.measured), "the measurement came with the conversion");
}

#[test]
fn a_roll_measurement_lies_between_the_frames_and_is_the_same_on_each() {
    let (mut s, ids) = roll(vec![roll_frame(0.0), roll_frame(1.5), roll_frame(-1.5)]);
    s.execute("develop.negative", &json!({"photos": ids})).unwrap();
    let own: Vec<_> = ids.iter().map(|id| measured(&s, *id)).collect();
    let r = s.execute("develop.negativeRoll", &json!({})).unwrap();
    assert_eq!(r["measured"], json!(ids), "{r}");
    assert_eq!(r["skipped"], json!([]), "{r}");
    let m = measured(&s, ids[0]);
    assert!(ids.iter().all(|id| measured(&s, *id) == m), "one measurement on every frame");
    for ch in 0..3 {
        let span = |f: fn(&lightcraft_develop::NegativeMeasurement) -> [f64; 3]| {
            let v: Vec<f64> = own.iter().map(|o| f(o)[ch]).collect();
            (v.iter().cloned().fold(f64::INFINITY, f64::min), v.iter().cloned().fold(f64::NEG_INFINITY, f64::max))
        };
        let (lo, hi) = span(|m| m.black);
        assert!(m.black[ch] >= lo && m.black[ch] <= hi, "black {ch}: {} not in {lo}..{hi}", m.black[ch]);
        let (lo, hi) = span(|m| m.white);
        assert!(m.white[ch] >= lo && m.white[ch] <= hi, "white {ch}: {} not in {lo}..{hi}", m.white[ch]);
    }
    assert!(own.iter().all(|o| *o != m));
    // one undo step gives each frame its own back
    s.execute("edit.undo", &json!({})).unwrap();
    for (id, o) in ids.iter().zip(&own) {
        assert_eq!(&measured(&s, *id), o);
    }
}

#[test]
fn a_roll_skips_a_frame_with_no_pixels_and_fails_when_none_contribute() {
    let (mut s, ids) = roll(vec![roll_frame(0.0), roll_frame(1.0), roll_frame(-1.0)]);
    // a crop narrower than a pixel of the scan has nothing to measure
    s.execute("library.select", &json!({"ids": [ids[2]], "active": ids[2]})).unwrap();
    s.execute("develop.merge", &json!({"settings": {"crop": {"geometry": {"rect": {"x0": 0.5, "y0": 0.0, "x1": 0.5001, "y1": 1.0}}}}})).unwrap();
    let r = s.execute("develop.negativeRoll", &json!({"photos": ids})).unwrap();
    assert_eq!(r["measured"], json!([ids[0], ids[1]]), "{r}");
    assert_eq!(r["skipped"][0]["id"], json!(ids[2]), "{r}");
    assert!(negative_of(&s, ids[2]).measured.is_none(), "a skipped frame is left as it was");
    assert!(negative_of(&s, ids[0]).measured.is_some());
    assert!(s.execute("develop.negativeRoll", &json!({"photos": [ids[2]]})).is_err());
}

/// The roll measures and writes the photos `ids` (or `id`) names, not the selection.
#[test]
fn a_roll_acts_on_the_photos_ids_names_and_not_on_the_selection() {
    let (mut s, ids) = roll(vec![roll_frame(0.0), roll_frame(1.0), roll_frame(-1.0), roll_frame(0.5)]);
    s.execute("library.select", &json!({"ids": [ids[0], ids[1]], "active": ids[0]})).unwrap();
    let r = s.execute("develop.negativeRoll", &json!({"ids": [ids[2], ids[3]]})).unwrap();
    assert_eq!(r["measured"], json!([ids[2], ids[3]]), "{r}");
    assert!(negative_of(&s, ids[2]).measured.is_some() && negative_of(&s, ids[3]).measured.is_some());
    assert!(negative_of(&s, ids[0]).measured.is_none() && negative_of(&s, ids[1]).measured.is_none(), "the selection is left as it was");
    let r = s.execute("develop.negativeRoll", &json!({"id": ids[0]})).unwrap();
    assert_eq!(r["measured"], json!([ids[0]]), "{r}");
    assert!(negative_of(&s, ids[1]).measured.is_none());
}

/// The positive of the roll's common gray patch in frame `id`, as its stored conversion renders it.
fn patch_positive(s: &Session, id: u64) -> [f32; 3] {
    lightcraft_pipeline::negative::pixel_converter(&s.develop_of(crate::PhotoId(id)).unwrap())(patch())
}

#[test]
fn frames_of_a_roll_render_a_shared_patch_closer_with_the_roll_measurement() {
    let (mut s, ids) = roll(vec![roll_frame(0.0), roll_frame(2.0), roll_frame(-2.0)]);
    s.execute("develop.negative", &json!({"photos": ids})).unwrap();
    let spread = |s: &Session| {
        let v: Vec<[f32; 3]> = ids.iter().map(|id| patch_positive(s, *id)).collect();
        (0..3)
            .map(|ch| v.iter().map(|p| p[ch]).fold(f32::NEG_INFINITY, f32::max) - v.iter().map(|p| p[ch]).fold(f32::INFINITY, f32::min))
            .sum::<f32>()
    };
    let own = spread(&s);
    s.execute("develop.negativeRoll", &json!({})).unwrap();
    let pooled = spread(&s);
    assert!(own > 0.05, "each frame's own levels move the patch: {own}");
    assert!(pooled < own * 0.1, "the roll's levels keep it where it was: {pooled} against {own}");
}

/// Frame `id` of `s` converted, then left with the conversion on and no measurement (as a pasted conversion leaves it).
fn unmeasured(s: &mut Session, id: u64) {
    s.execute("library.select", &json!({"ids": [id], "active": id})).unwrap();
    s.execute("develop.negative", &json!({})).unwrap();
    s.execute("develop.merge", &json!({"settings": {"negative": {"measured": null}}})).unwrap();
    let n = negative_of(s, id);
    assert!(n.enabled && n.measured.is_none(), "{n:?}");
}

#[test]
fn a_paste_without_the_conversion_leaves_an_unmeasured_photo_alone() {
    let (mut s, ids) = roll(vec![roll_frame(0.0), roll_frame(1.0)]);
    unmeasured(&mut s, ids[1]);
    s.execute("library.select", &json!({"ids": [ids[0]], "active": ids[0]})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5})).unwrap();
    s.execute("develop.copy", &json!({"groups": ["light"]})).unwrap();
    s.execute("library.select", &json!({"ids": [ids[1]], "active": ids[1]})).unwrap();
    let r = s.execute("develop.paste", &json!({})).unwrap();
    assert!(r.get("notMeasured").is_none(), "{r}");
    assert!(negative_of(&s, ids[1]).measured.is_none(), "a paste of Light does not measure");
    // a conversion pasted without its measurement still measures
    copy_from(&mut s, ids[0], json!(["convertNegative"]));
    s.execute("library.select", &json!({"ids": [ids[1]], "active": ids[1]})).unwrap();
    s.execute("develop.paste", &json!({})).unwrap();
    assert!(negative_of(&s, ids[1]).measured.is_some(), "a pasted conversion measures");
}

/// A crop with no pixels at the size of the scan, set on frame `id`.
fn crop_without_pixels(s: &mut Session, id: u64) {
    s.execute("library.select", &json!({"ids": [id], "active": id})).unwrap();
    s.execute("develop.merge", &json!({"settings": {"crop": {"geometry": {"rect": {"x0": 0.5, "y0": 0.0, "x1": 0.5001, "y1": 1.0}}}}})).unwrap();
}

#[test]
fn a_selection_with_a_crop_without_pixels_fails_as_one_photo_does() {
    let (mut s, ids) = roll(vec![roll_frame(0.0), roll_frame(1.0)]);
    crop_without_pixels(&mut s, ids[1]);
    assert!(s.execute("develop.negative", &json!({"photos": [ids[1]]})).is_err(), "alone");
    let r = s.execute("develop.negative", &json!({"photos": ids}));
    assert!(r.is_err(), "{r:?}");
    assert!(!negative_of(&s, ids[0]).enabled, "nothing changed");
    // a paste is tolerant: the frame is listed and the others are pasted
    copy_from(&mut s, ids[0], json!(["convertNegative"]));
    s.execute("library.select", &json!({"ids": [ids[1]], "active": ids[1]})).unwrap();
    let r = s.execute("develop.paste", &json!({})).unwrap();
    assert_eq!(r["notMeasured"][0]["id"], json!(ids[1]), "{r}");
}

#[test]
fn photos_run_without_a_selection() {
    let (mut s, ids) = roll(vec![roll_frame(0.0), roll_frame(1.0)]);
    s.execute("library.select", &json!({"ids": []})).unwrap();
    assert!(s.execute("develop.negative", &json!({})).is_err(), "no photos named, nothing selected");
    s.execute("develop.negative", &json!({"photos": ids})).unwrap();
    assert!(ids.iter().all(|id| negative_of(&s, *id).enabled));
    s.execute("library.select", &json!({"ids": []})).unwrap();
    assert!(s.execute("develop.negativeRoll", &json!({})).is_err());
    let r = s.execute("develop.negativeRoll", &json!({"photos": ids})).unwrap();
    assert_eq!(r["measured"].as_array().map(Vec::len), Some(2), "{r}");
}

#[test]
fn updating_a_preset_keeps_which_negative_groups_it_had() {
    let (mut s, ids) = roll(vec![roll_frame(0.0), roll_frame(1.5)]);
    s.execute("develop.negative", &json!({"preset": "Gold 200"})).unwrap();
    let keys = |s: &Session, pid: &str| -> Vec<String> {
        let p = s.presets.iter().find(|p| p.id == pid).unwrap();
        p.settings["negative"].as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default()
    };
    let measurement = |k: &String| lightcraft_develop::presets::MEASUREMENT_KEYS.contains(&k.as_str());
    let make = |s: &mut Session, name: &str, groups: serde_json::Value| {
        s.execute("preset.create", &json!({"name": name, "groups": groups})).unwrap()["id"].as_str().unwrap().to_string()
    };
    let conversion = make(&mut s, "Conversion", json!(["convertNegative"]));
    let measuring = make(&mut s, "Measuring", json!(["negativeMeasurement"]));
    let both = make(&mut s, "Both", json!(["convertNegative", "negativeMeasurement"]));
    let before: Vec<_> = [&conversion, &measuring, &both].iter().map(|p| keys(&s, p)).collect();
    // a photo with another conversion and measurement
    s.execute("library.select", &json!({"ids": [ids[1]], "active": ids[1]})).unwrap();
    s.execute("develop.negative", &json!({"preset": "Portra 400"})).unwrap();
    for p in [&conversion, &measuring, &both] {
        s.execute("preset.update", &json!({"id": p})).unwrap();
    }
    let after: Vec<_> = [&conversion, &measuring, &both].iter().map(|p| keys(&s, p)).collect();
    assert!(!before[0].is_empty() && !before[1].is_empty() && !before[2].is_empty(), "{before:?}");
    assert!(after[0].iter().all(|k| !measurement(k)), "the conversion preset gained a measurement: {after:?}");
    assert!(after[1].iter().all(measurement), "the measurement preset gained the conversion: {after:?}");
    assert!(after[2].iter().any(measurement) && after[2].iter().any(|k| !measurement(k)), "{after:?}");
    for (b, a) in before.iter().zip(&after) {
        let (mut b, mut a) = (b.clone(), a.clone());
        b.sort();
        a.sort();
        assert_eq!(a, b, "the keys stay the same");
    }
}

/// A preset made from a photo whose conversion is off (a roll measurement leaves it off) keeps the measurement when
/// that is what was asked for, and never carries the conversion.
#[test]
fn a_measurement_only_preset_from_an_unconverted_photo_keeps_its_measurement() {
    let (mut s, _) = roll(vec![roll_frame(0.0), roll_frame(1.5)]);
    s.execute("develop.negativeRoll", &json!({})).unwrap();
    assert!(!negative(&s).enabled && negative(&s).measured.is_some(), "measured, not converted");
    let created = s.execute("preset.create", &json!({"name": "Roll", "groups": ["negativeMeasurement"]})).unwrap();
    let id = created["id"].as_str().unwrap().to_string();
    let negative_of_preset = |s: &Session| s.presets.iter().find(|p| p.id == id).unwrap().settings["negative"].clone();
    let n = negative_of_preset(&s);
    let keys = |n: &serde_json::Value| -> Vec<String> { n.as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default() };
    for k in ["measured", "measure_neutral", "measure_border"] {
        assert!(keys(&n).contains(&k.to_string()), "{k} in {n}");
    }
    assert!(!keys(&n).contains(&"enabled".to_string()), "{n}");
    // updating it from the same photo, by its groups or by its own keys, keeps them
    for update in [json!({"id": id}), json!({"id": id, "groups": ["negativeMeasurement"]})] {
        s.execute("preset.update", &update).unwrap();
        let n = negative_of_preset(&s);
        assert!(keys(&n).contains(&"measured".to_string()) && !keys(&n).contains(&"enabled".to_string()), "{update}: {n}");
    }
    // a conversion-only preset from that photo has no conversion to carry
    let conv = s.execute("preset.create", &json!({"name": "Conv", "groups": ["convertNegative"]})).unwrap();
    let conv = s.presets.iter().find(|p| p.id == conv["id"].as_str().unwrap()).unwrap();
    assert!(conv.settings.get("negative").is_none(), "{}", conv.settings);
}

/// A flat frame converts without a measurement: a preset made from it states none, so it does not clear one.
fn flat_converted_pair() -> (Session, Vec<u64>) {
    let flat = lightcraft_raster::Rgb32f::from_fn(96, 64, |_, _| [0.8, 0.5, 0.3]);
    let (mut s, ids) = roll(vec![roll_frame(0.0), flat]);
    s.execute("develop.negative", &json!({"photos": [ids[0]]})).unwrap();
    s.execute("library.select", &json!({"ids": [ids[1]], "active": ids[1]})).unwrap();
    s.execute("develop.negative", &json!({})).unwrap();
    let n = negative_of(&s, ids[1]);
    assert!(n.enabled && n.measured.is_none(), "converted, not measured: {n:?}");
    (s, ids)
}

#[test]
fn updating_a_measurement_preset_from_a_converted_unmeasured_photo_keeps_its_measurement() {
    let (mut s, ids) = flat_converted_pair();
    s.execute("library.select", &json!({"ids": [ids[0]], "active": ids[0]})).unwrap();
    let id = s.execute("preset.create", &json!({"name": "Measured", "groups": ["negativeMeasurement"]})).unwrap()["id"].as_str().unwrap().to_string();
    s.execute("library.select", &json!({"ids": [ids[1]], "active": ids[1]})).unwrap();
    s.execute("preset.update", &json!({"id": id})).unwrap();
    let held = s.presets.iter().find(|p| p.id == id).unwrap().settings["negative"].clone();
    assert!(held["measured"].is_object(), "the preset keeps its measurement: {held}");
}

#[test]
fn a_preset_from_a_converted_unmeasured_photo_leaves_the_measurement_it_is_applied_to() {
    let (mut s, ids) = flat_converted_pair();
    let own = measured(&s, ids[0]);
    let both = s.execute("preset.create", &json!({"name": "Both", "groups": ["convertNegative", "negativeMeasurement"]})).unwrap();
    let both = both["id"].as_str().unwrap();
    s.execute("library.select", &json!({"ids": [ids[0]], "active": ids[0]})).unwrap();
    s.execute("preset.apply", &json!({"id": both})).unwrap();
    assert_eq!(measured(&s, ids[0]), own, "the measurement stays");
}

/// `develop.merge` of a measurement with no border pairs it with the default border, not the photo's own.
#[test]
fn merging_a_measurement_without_a_border_sets_the_border_it_was_made_with() {
    let (mut s, ids) = roll(vec![roll_frame(0.0), roll_frame(1.0)]);
    s.execute("develop.negative", &json!({"photos": [ids[0]], "border": 20})).unwrap();
    assert!(negative_of(&s, ids[0]).measure_border > lightcraft_develop::DEFAULT_MEASURE_BORDER);
    let m = serde_json::to_value(measured(&s, ids[0])).unwrap();
    s.execute("library.select", &json!({"ids": [ids[0]], "active": ids[0]})).unwrap();
    s.execute("develop.merge", &json!({"settings": {"negative": {"measured": m}}})).unwrap();
    assert_eq!(negative_of(&s, ids[0]).measure_border, lightcraft_develop::DEFAULT_MEASURE_BORDER);
}

/// The groups an update names are kept from the preset too when the photo has nothing to state for them.
#[test]
fn updating_a_preset_with_groups_from_an_unconverted_photo_keeps_its_negative_values() {
    let (mut s, ids) = roll(vec![roll_frame(0.0), roll_frame(1.5)]);
    s.execute("develop.negative", &json!({"photos": [ids[0]]})).unwrap();
    let both = ["convertNegative", "negativeMeasurement"];
    let id = s.execute("preset.create", &json!({"name": "Held", "groups": both})).unwrap()["id"].as_str().unwrap().to_string();
    let held = s.presets.iter().find(|p| p.id == id).unwrap().settings["negative"].clone();
    assert!(held["enabled"] == true && held["measured"].is_object(), "{held}");
    // a photo whose conversion is off and that has no measurement
    s.execute("library.select", &json!({"ids": [ids[1]], "active": ids[1]})).unwrap();
    assert!(!negative_of(&s, ids[1]).enabled);
    s.execute("preset.update", &json!({"id": id, "groups": both})).unwrap();
    assert_eq!(s.presets.iter().find(|p| p.id == id).unwrap().settings["negative"], held);
    // only the conversion group: the measurement is not one of the groups, so it is not kept
    s.execute("preset.update", &json!({"id": id, "groups": ["convertNegative"]})).unwrap();
    let n = s.presets.iter().find(|p| p.id == id).unwrap().settings["negative"].clone();
    assert_eq!(n["enabled"], held["enabled"], "{n}");
    assert!(n.get("measured").is_none(), "{n}");
}

/// Updating from a photo that states neither group (conversion off, no measurement) leaves the preset's own.
#[test]
fn updating_a_preset_from_an_unconverted_unmeasured_photo_keeps_what_it_holds() {
    let (mut s, ids) = roll(vec![roll_frame(0.0), roll_frame(1.5)]);
    s.execute("develop.negative", &json!({"preset": "Gold 200"})).unwrap();
    let make = |s: &mut Session, name: &str, group: &str| {
        s.execute("preset.create", &json!({"name": name, "groups": [group]})).unwrap()["id"].as_str().unwrap().to_string()
    };
    let conversion = make(&mut s, "Conversion", "convertNegative");
    let measuring = make(&mut s, "Measuring", "negativeMeasurement");
    let held = |s: &Session, pid: &str| s.presets.iter().find(|p| p.id == pid).unwrap().settings["negative"].clone();
    let before = [held(&s, &conversion), held(&s, &measuring)];
    assert!(before.iter().all(|n| n.as_object().is_some_and(|o| !o.is_empty())), "{before:?}");
    // the second frame has no conversion and no measurement
    s.execute("library.select", &json!({"ids": [ids[1]], "active": ids[1]})).unwrap();
    assert_eq!(negative(&s), lightcraft_develop::Negative::default());
    for p in [&conversion, &measuring] {
        s.execute("preset.update", &json!({"id": p})).unwrap();
    }
    assert_eq!([held(&s, &conversion), held(&s, &measuring)], before);
}

/// A preset that holds no conversion key gets none from an update from an unconverted photo: no empty `negative`.
#[test]
fn updating_a_preset_that_holds_no_negative_keys_from_an_unconverted_photo_adds_no_negative_object() {
    let (mut s, ids) = roll(vec![roll_frame(0.0), roll_frame(1.5)]);
    let id = s.execute("preset.create", &json!({"name": "Light", "groups": ["light"]})).unwrap()["id"].as_str().unwrap().to_string();
    assert!(s.presets.iter().find(|p| p.id == id).unwrap().settings.get("negative").is_none());
    s.execute("library.select", &json!({"ids": [ids[1]], "active": ids[1]})).unwrap();
    assert!(!negative_of(&s, ids[1]).enabled);
    s.execute("preset.update", &json!({"id": id, "groups": ["light", "convertNegative", "negativeMeasurement"]})).unwrap();
    let settings = &s.presets.iter().find(|p| p.id == id).unwrap().settings;
    assert!(settings.get("negative").is_none(), "{settings}");
}

/// The split commands write nothing when a frame's settings moved after the plan, nothing when stopped, and what the
/// command writes when they did not.
#[test]
fn a_planned_roll_and_a_planned_conversion_apply_only_to_the_selection_they_read() {
    use crate::cmd::negative::{ConvertPlan, RollPlan};
    use std::sync::atomic::AtomicBool;
    let (mut s, ids) = roll(vec![roll_frame(0.0), roll_frame(1.0), roll_frame(-1.0)]);
    let (never, stop) = (AtomicBool::new(false), AtomicBool::new(true));
    // stopped: nothing to apply
    assert!(RollPlan::new(&mut s, &json!({"photos": ids})).unwrap().run(&stop, &|_, _| {}).is_none());
    assert!(ConvertPlan::new(&mut s, &json!({"photos": ids})).unwrap().run(&stop, &|_, _| {}).is_none());
    // a frame edited after the plan: refused, and the other frames are left as they were
    let run = RollPlan::new(&mut s, &json!({"photos": ids})).unwrap().run(&never, &|_, _| {}).unwrap();
    s.execute("library.select", &json!({"ids": [ids[1]], "active": ids[1]})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    let edited = s.commits();
    assert!(run.apply(&mut s).unwrap_err().to_string().contains("changed"));
    assert_eq!(s.commits(), edited);
    assert!(ids.iter().all(|id| negative_of(&s, *id).measured.is_none()));
    let run = ConvertPlan::new(&mut s, &json!({"photos": ids})).unwrap().run(&never, &|_, _| {}).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 2.0})).unwrap();
    let edited = s.commits();
    assert!(run.apply(&mut s).is_err());
    assert_eq!(s.commits(), edited);
    assert!(ids.iter().all(|id| !negative_of(&s, *id).enabled));
    // unchanged: one undo step, as the command
    let (mut a, ids) = roll(vec![roll_frame(0.0), roll_frame(1.0)]);
    let steps = a.commits();
    let progress = std::sync::Mutex::new(Vec::new());
    let run = ConvertPlan::new(&mut a, &json!({"photos": ids})).unwrap().run(&never, &|d, t| progress.lock().unwrap().push((d, t))).unwrap();
    run.apply(&mut a).unwrap();
    assert_eq!(a.commits(), steps + 1);
    let counted = progress.lock().unwrap().clone();
    assert_eq!(counted.last(), Some(&(2, 2)));
    assert!(counted.windows(2).all(|w| w[0].0 <= w[1].0), "the counts arrive in order: {counted:?}");
    assert!(ids.iter().all(|id| negative_of(&a, *id).enabled && negative_of(&a, *id).measured.is_some()));
}

#[test]
fn committing_a_negative_interaction_keeps_the_failed_measurement_for_its_preview() {
    let mut s = flat_frame();
    s.execute("develop.beginInteraction", &json!({"label": "Convert"})).unwrap();
    let first = s.execute("develop.negative", &json!({})).unwrap();
    assert!(first["notMeasured"].is_string(), "{first}");
    s.execute("develop.endInteraction", &json!({})).unwrap();
    let next = s.execute("develop.negative", &json!({"preset": "Gold 200"})).unwrap();
    assert!(next.get("notMeasured").is_none(), "{next}");
    assert_eq!(negative(&s).preset, "Gold 200");
    // Undo of the preset and the conversion really turns it off. A new
    // conversion must try again even on the same preview.
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(!negative(&s).enabled);
    let retry = s.execute("develop.negative", &json!({})).unwrap();
    assert!(retry["notMeasured"].is_string(), "{retry}");
}

#[test]
fn a_flat_frame_reports_the_missing_measurement_once_across_edits_and_picks() {
    let mut s = flat_frame();
    let first = s.execute("develop.negative", &json!({})).unwrap();
    assert!(first["notMeasured"].is_string());
    for (command, params) in [
        ("develop.negative", json!({"preset": "Gold 200"})),
        ("develop.negativePick", json!({"x": 0.2, "y": 0.3})),
        ("develop.negativePick", json!({"x": 0.6, "y": 0.7, "target": "gray"})),
    ] {
        let r = s.execute(command, &params).unwrap();
        assert!(r.get("notMeasured").is_none() && r.get("border").is_none(), "{command}: {r}");
    }
    let n = negative(&s);
    assert!(n.base.is_some() && n.gray.is_some() && n.measured.is_none(), "{n:?}");
    assert_eq!(n.preset, "Gold 200");
}

#[test]
fn enabling_a_hidden_negative_retries_a_failed_measurement_once() {
    let mut s = flat_frame();
    s.execute("develop.negative", &json!({})).unwrap();
    for (command, params) in [("develop.negative", json!({})), ("develop.negativePick", json!({"x": 0.4, "y": 0.3}))] {
        s.execute("develop.sectionEnabled", &json!({"section": "negative", "enabled": false})).unwrap();
        let retry = s.execute(command, &params).unwrap();
        assert!(retry["notMeasured"].is_string(), "{command} re-enables the conversion: {retry}");
        let again = s.execute(command, &params).unwrap();
        assert!(again.get("notMeasured").is_none(), "{command} left the conversion on: {again}");
    }
}

#[test]
fn a_flat_pick_does_not_prevent_measuring_a_different_crop_or_source() {
    use crate::media::SourceLevel;
    let mut s = flat_frame();
    s.execute("develop.negativePick", &json!({"x": 0.5, "y": 0.5})).unwrap();
    let edit = s.execute("develop.negative", &json!({"clearBase": true})).unwrap();
    assert!(edit.get("notMeasured").is_none() && negative(&s).base.is_none(), "{edit}");
    s.execute("crop.set", &json!({"rect": [0.0, 0.0, 0.5, 1.0]})).unwrap();
    let changed = s.execute("develop.negative", &json!({})).unwrap();
    assert!(changed["notMeasured"].is_string(), "{changed}");
    let id = s.active().unwrap();
    let scan = std::sync::Arc::new(lightcraft_raster::Rgb32f::from_fn(48, 32, |_, y| [0.1 + y as f32 / 40.0; 3]));
    s.media.insert(id, SourceLevel::Preview, scan);
    s.execute("develop.negative", &json!({})).unwrap();
    assert!(negative(&s).measured.is_some(), "the replacement scan has a tonal range");
}

#[test]
fn decoding_the_same_flat_scan_again_keeps_the_failed_measurement() {
    use crate::media::SourceLevel;
    let mut s = flat_frame();
    let first = s.execute("develop.negative", &json!({})).unwrap();
    assert!(first["notMeasured"].is_string(), "{first}");
    let id = s.active().unwrap();
    // a decode of the same pixels in a new allocation (a render job's, a smart preview's)
    let same = s.media.get(id, SourceLevel::Preview).map(|a| std::sync::Arc::new((*a).clone())).unwrap();
    s.media.insert(id, SourceLevel::Preview, same);
    let edit = s.execute("develop.negative", &json!({"preset": "Gold 200"})).unwrap();
    assert!(edit.get("notMeasured").is_none(), "{edit}");
}

#[test]
fn switching_the_conversion_on_again_by_the_eye_or_undo_retries_a_failed_measurement() {
    let section = |s: &mut Session, enabled: bool| s.execute("develop.sectionEnabled", &json!({"section": "negative", "enabled": enabled})).unwrap();
    // the eye
    let mut s = flat_frame();
    s.execute("develop.negative", &json!({})).unwrap();
    section(&mut s, false);
    section(&mut s, true);
    let retry = s.execute("develop.negative", &json!({"preset": "Gold 200"})).unwrap();
    assert!(retry["notMeasured"].is_string(), "{retry}");
    let again = s.execute("develop.negative", &json!({"preset": "Portra 400"})).unwrap();
    assert!(again.get("notMeasured").is_none(), "{again}");
    // Undo of a switch off
    let mut s = flat_frame();
    s.execute("develop.negative", &json!({})).unwrap();
    s.execute("develop.negative", &json!({"on": false})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    let retry = s.execute("develop.negative", &json!({"preset": "Gold 200"})).unwrap();
    assert!(retry["notMeasured"].is_string(), "{retry}");
}

/// A batch reads its frames without caching them, so the failure it remembers must not need a cached preview.
#[test]
fn a_batch_retries_a_failed_measurement_when_the_raw_decode_would_change() {
    let flat = lightcraft_raster::Rgb32f::from_fn(96, 64, |_, _| [0.8, 0.5, 0.3]);
    let (mut s, ids) = roll(vec![flat]);
    let p = json!({"photos": ids});
    let first = s.execute("develop.negative", &json!({})).unwrap();
    assert!(first["notMeasured"].is_string(), "{first}");
    assert_eq!(crate::cmd::negative::ConvertPlan::new(&mut s, &p).unwrap().frames(), 0, "reuse the current raw preview");
    s.execute("develop.merge", &json!({"settings":{"detail":{"nr_outliers":true}}})).unwrap();
    assert!(s.develop_of(crate::PhotoId(ids[0])).unwrap().removes_hot_pixels());
    assert_eq!(crate::cmd::negative::ConvertPlan::new(&mut s, &p).unwrap().frames(), 1, "the old preview no longer represents the scan");
}

#[test]
fn an_uncached_batch_retries_a_changed_raw_decode() {
    use crate::media::{RawDecode, SourceLevel};
    use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
    let mut s = Session::new();
    let id = PhotoId(1);
    let mut photo = Photo::new(id, Source::File { path: "scan.dng".into() }, "scan.dng", "DNG", 96, 64, "2026-01-01T00:00:00");
    photo.kind = MediaKind::Raw;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    s.media.file_loader = Some(std::sync::Arc::new(|_: &str, _: usize, decode: RawDecode<'_>| {
        let pixels = if decode.outliers { roll_frame(0.0) } else { lightcraft_raster::Rgb32f::from_fn(96, 64, |_, _| [0.8, 0.5, 0.3]) };
        Ok((pixels, lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() }))
    }));
    s.execute("library.select", &json!({"ids":[id]})).unwrap();
    let p = json!({"photos":[id]});
    let first = s.execute("develop.negative", &p).unwrap();
    assert!(first["notMeasured"].is_string(), "{first}");
    assert!(!s.media.has_source(id, SourceLevel::Preview));
    assert_eq!(crate::cmd::negative::ConvertPlan::new(&mut s, &p).unwrap().frames(), 0, "reuse the current scan");
    s.execute("develop.merge", &json!({"settings":{"detail":{"nr_outliers":true}}})).unwrap();
    s.execute("develop.negative", &p).unwrap();
    assert!(negative_of(&s, id.0).measured.is_some(), "the new decode has a tonal range");
}

#[test]
fn a_detached_flat_scan_still_has_to_be_readable_for_a_listed_edit() {
    use crate::media::{RawDecode, SourceLevel};
    use lightcraft_catalog::{Op, Photo, PhotoId, Source};
    let mut s = Session::new();
    let id = PhotoId(1);
    let photo = Photo::new(id, Source::File { path: "scan.png".into() }, "scan.png", "PNG", 96, 64, "2026-01-01T00:00:00");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    s.media.file_loader = Some(std::sync::Arc::new(|_: &str, _: usize, _: RawDecode<'_>| {
        Ok((lightcraft_raster::Rgb32f::from_fn(96, 64, |_, _| [0.8, 0.5, 0.3]), Default::default()))
    }));
    let params = json!({"photos":[id]});
    let first = s.execute("develop.negative", &params).unwrap();
    assert!(first["notMeasured"].is_string(), "{first}");
    assert!(!s.media.has_source(id, SourceLevel::Preview));
    let same = s.execute("develop.negative", &params).unwrap();
    assert!(same.get("notMeasured").is_none() && same.get("border").is_none(), "{same}");

    s.media.file_loader = Some(std::sync::Arc::new(|_: &str, _: usize, _: RawDecode<'_>| Err("scan unavailable".into())));
    let edit = json!({"photos":[id],"preset":"Gold 200"});
    let before = s.develop_of(id).unwrap();
    let err = s.execute("develop.negative", &edit).unwrap_err();
    assert!(err.to_string().contains("scan unavailable"), "{err}");
    assert_eq!(s.develop_of(id).unwrap(), before);

    s.media.file_loader = Some(std::sync::Arc::new(|_: &str, _: usize, _: RawDecode<'_>| Ok((roll_frame(0.0), Default::default()))));
    s.execute("develop.negative", &edit).unwrap();
    assert!(negative_of(&s, id.0).measured.is_some(), "measure the replacement scan");
}

#[test]
fn a_late_batch_result_does_not_label_a_replacement_preview_as_flat() {
    let flat = lightcraft_raster::Rgb32f::from_fn(96, 64, |_, _| [0.8, 0.5, 0.3]);
    let (mut s, ids) = roll(vec![flat]);
    let id = crate::PhotoId(ids[0]);
    let never = std::sync::atomic::AtomicBool::new(false);
    let p = json!({"photos": ids});
    let run = crate::cmd::negative::ConvertPlan::new(&mut s, &p).unwrap().run(&never, &|_, _| {}).unwrap();
    s.media.insert(id, crate::media::SourceLevel::Preview, std::sync::Arc::new(roll_frame(0.0)));
    run.apply(&mut s).unwrap();
    s.execute("develop.negative", &p).unwrap();
    assert!(negative_of(&s, ids[0]).measured.is_some(), "measure the replacement, which has a tonal range");
}

#[test]
fn converting_listed_flat_scans_without_a_cached_preview_reports_them_once() {
    use crate::media::SourceLevel;
    let flat = || lightcraft_raster::Rgb32f::from_fn(96, 64, |_, _| [0.8, 0.5, 0.3]);
    let (mut s, ids) = roll(vec![flat(), flat()]);
    let params = json!({"photos": ids});
    let never = std::sync::atomic::AtomicBool::new(false);
    let run = crate::cmd::negative::ConvertPlan::new(&mut s, &params).unwrap().run(&never, &|_, _| {}).unwrap();
    for id in &ids {
        s.media.forget(crate::PhotoId(*id));
    }
    let first = run.apply(&mut s).unwrap();
    assert_eq!(first["notMeasured"].as_array().map(Vec::len), Some(2), "{first}");
    assert!(ids.iter().all(|id| !s.media.has_source(crate::PhotoId(*id), SourceLevel::Preview)));
    let plan = crate::cmd::negative::ConvertPlan::new(&mut s, &params).unwrap();
    assert_eq!(plan.frames(), 0, "neither frame is read again");
    let again = plan.run(&never, &|_, _| {}).unwrap().apply(&mut s).unwrap();
    assert!(again.get("notMeasured").is_none(), "{again}");
    // the same pixels decoded later are still the failed scan; other pixels are not
    let id = crate::PhotoId(ids[0]);
    s.media.insert(id, SourceLevel::Preview, std::sync::Arc::new(flat()));
    let edit = s.execute("develop.negative", &json!({"photos": [ids[0]], "preset": "Gold 200"})).unwrap();
    assert!(edit.get("notMeasured").is_none(), "{edit}");
    s.media.insert(id, SourceLevel::Preview, std::sync::Arc::new(roll_frame(0.0)));
    s.execute("develop.negative", &json!({"photos": [ids[0]]})).unwrap();
    assert!(negative_of(&s, ids[0]).measured.is_some(), "the replacement scan is measured");
}

#[test]
fn a_paste_that_cannot_measure_a_flat_scan_reports_it_once() {
    let flat = lightcraft_raster::Rgb32f::from_fn(96, 64, |_, _| [0.8, 0.5, 0.3]);
    let (mut s, ids) = roll(vec![roll_frame(0.0), flat]);
    copy_from(&mut s, ids[0], json!(["convertNegative"]));
    s.execute("library.select", &json!({"ids": [ids[1]], "active": ids[1]})).unwrap();
    let pasted = s.execute("develop.paste", &json!({})).unwrap();
    assert_eq!(pasted["notMeasured"][0]["id"], json!(ids[1]), "{pasted}");
    let edit = s.execute("develop.negative", &json!({"preset": "Portra 400"})).unwrap();
    assert!(edit.get("notMeasured").is_none(), "{edit}");
}
