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
    // the crop is in the oriented photo: the same box after a turn covers other pixels of the scan
    s.execute("photo.rotateRight", &json!({})).unwrap();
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
        let step = lightcraft_catalog::HistoryStep { label: "Auto step".into(), settings: settings.clone() };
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
        s.execute("develop.set", &json!({"control": "negative.temp", "value": 40})).unwrap();
        let shown = s.develop_of(id).unwrap().wb;
        assert_eq!(shown.mode, lightcraft_develop::WbMode::Auto);
        assert_ne!(shown, custom, "worked out from the pixels now available");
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
