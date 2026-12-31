//! Color Grading wheel commands.

use std::sync::Arc;

use lightcraft_color::{REC2020, SRGB, transfer::srgb_to_linear};
use lightcraft_develop::{ColorGrading, Process, Treatment, Wheel};
use lightcraft_pipeline::SourceInfo;
use lightcraft_raster::Rgb32f;
use serde_json::json;

use crate::media::{DecodedSource, SourceLevel, Twin};
use crate::{EngineError, Session};

fn grading(s: &Session) -> ColorGrading {
    s.develop_of(s.active().unwrap()).unwrap().grading
}

fn enabled(s: &Session, id: &str) -> bool {
    s.commands().into_iter().find(|c| c.id == id).unwrap().enabled
}

/// The demo library with a distinct tint on every wheel and Blending and Balance moved.
fn tinted() -> Session {
    let mut s = Session::with_demo();
    s.execute(
        "develop.set",
        &json!({"values": {
            "grading.shadows.hue": 200, "grading.shadows.sat": 40, "grading.shadows.lum": -12,
            "grading.midtones.hue": 30, "grading.midtones.sat": 20,
            "grading.highlights.hue": 50, "grading.highlights.lum": 15,
            "grading.global.hue": 120, "grading.global.sat": 10,
            "grading.blending": 70, "grading.balance": -25,
        }}),
    )
    .unwrap();
    s
}

#[test]
fn paste_carries_a_wheel_to_another_in_one_undo_step() {
    let mut s = tinted();
    s.clipboard = Some(json!({"light": {}}));
    let before = grading(&s);
    assert!(!enabled(&s, "grading.pasteWheel"));
    let undo = s.undo.len();
    s.execute("grading.copyWheel", &json!({"wheel": "shadows"})).unwrap();
    assert!(enabled(&s, "grading.pasteWheel"));
    assert_eq!(s.undo.len(), undo);
    s.execute("grading.pasteWheel", &json!({"wheel": "highlights"})).unwrap();
    assert_eq!(grading(&s), ColorGrading { highlights: before.shadows, ..before });
    assert_eq!(s.undo.len(), undo + 1);
    assert_eq!(s.clipboard, Some(json!({"light": {}})), "copied develop settings stay");
    // the same values again: nothing to record
    s.execute("grading.pasteWheel", &json!({"wheel": "highlights"})).unwrap();
    assert_eq!(s.undo.len(), undo + 1);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(grading(&s), before);
}

#[test]
fn replay_copies_the_wheel_before_pasting_it() {
    let mut s = tinted();
    s.execute("grading.copyWheel", &json!({"wheel": "shadows"})).unwrap();
    s.execute("grading.pasteWheel", &json!({"wheel": "highlights"})).unwrap();
    let calls = s.execute("journal.list", &json!({})).unwrap();

    let mut replay = Session::with_demo();
    for call in calls.as_array().unwrap() {
        replay.execute(call["command"].as_str().unwrap(), &call["params"]).unwrap();
    }
    assert_eq!(grading(&replay), grading(&s));
}

#[test]
fn reset_one_wheel_preserves_the_other_settings_and_is_undoable() {
    let mut s = tinted();
    let before = grading(&s);
    let undo = s.undo.len();
    s.execute("grading.resetWheel", &json!({"wheel": "midtones"})).unwrap();
    assert_eq!(grading(&s), ColorGrading { midtones: Wheel::default(), ..before });
    assert_eq!(s.undo.len(), undo + 1);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(grading(&s), before);
}

#[test]
fn setting_and_sampling_a_wheel_color_each_take_one_undo_step() {
    let mut s = tinted();
    let before = grading(&s);
    let undo = s.undo.len();
    for (command, params) in [
        ("grading.setWheelColor", json!({"wheel": "shadows", "hue": 180, "sat": 60})),
        ("grading.pickWheelColor", json!({"wheel": "shadows", "x": 0.5, "y": 0.5})),
    ] {
        let result = s.execute(command, &params).unwrap();
        if command == "grading.setWheelColor" {
            assert_eq!(result["hue"], params["hue"].as_f64().unwrap());
            assert_eq!(result["sat"], params["sat"].as_f64().unwrap());
        }
        let changed = grading(&s);
        assert_ne!((changed.shadows.hue, changed.shadows.sat), (before.shadows.hue, before.shadows.sat));
        assert_eq!(changed.shadows.lum, before.shadows.lum);
        assert_eq!(
            changed,
            ColorGrading {
                shadows: Wheel { hue: result["hue"].as_f64().unwrap(), sat: result["sat"].as_f64().unwrap(), ..before.shadows },
                ..before
            }
        );
        assert_eq!(s.undo.len(), undo + 1);
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(grading(&s), before);
    }
}

#[test]
fn wheel_pick_with_an_eye_off_samples_as_if_that_wheel_were_neutral() {
    let mut s = tinted();
    s.execute("develop.set", &json!({"values": {"grading.global.hue": 120, "grading.global.sat": 95, "grading.global.lum": -30}})).unwrap();
    let before = grading(&s);
    let args = json!({"wheel": "shadows", "x": 0.5, "y": 0.5});
    let shown = s.execute("grading.pickWheelColor", &args).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    let mut hidden = args.clone();
    hidden["hidden"] = json!([false, false, false, true]);
    let from_hidden = s.execute("grading.pickWheelColor", &hidden).unwrap();
    assert_eq!(grading(&s).global, before.global);
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("grading.resetWheel", &json!({"wheel": "global"})).unwrap();
    assert_eq!(s.execute("grading.pickWheelColor", &args).unwrap(), from_hidden);
    assert_eq!(shown, from_hidden, "the pick reads before grading even with the eye on");
}

#[test]
fn wheel_pick_ignores_all_grading_and_repeating_it_adds_no_undo_step() {
    for process in [Process::V17, Process::V19, Process::V22] {
        let mut s = tinted();
        s.execute("develop.merge", &json!({"settings": {"process": process.version().0}})).unwrap();
        s.execute("develop.set", &json!({"values": {"grading.global.hue": 120, "grading.global.sat": 95, "grading.global.lum": -30}})).unwrap();
        let before = grading(&s);
        let args = json!({"wheel": "shadows", "x": 0.5, "y": 0.5});
        let shown = s.execute("grading.pickWheelColor", &args).unwrap();
        let undo = s.undo.len();
        for flags in [json!([false, false, false, true]), json!([true, true, true, true]), json!(null)] {
            let mut hidden = args.clone();
            hidden["hidden"] = flags;
            assert_eq!(s.execute("grading.pickWheelColor", &hidden).unwrap(), shown);
            assert_eq!(s.undo.len(), undo, "the same pick adds no undo step");
        }
        assert_eq!(grading(&s).global, before.global);
        for flags in [json!([]), json!([true]), json!([0, 0, 0, 0]), json!([false, false, false, false, false])] {
            let mut bad = args.clone();
            bad["hidden"] = flags;
            let graded = grading(&s);
            assert!(matches!(s.execute("grading.pickWheelColor", &bad), Err(EngineError::BadParams { .. })));
            assert_eq!(grading(&s), graded);
            assert_eq!(s.undo.len(), undo);
        }
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(grading(&s), before);
        s.execute("grading.resetWheel", &json!({})).unwrap();
        assert_eq!(s.execute("grading.pickWheelColor", &args).unwrap(), shown);
    }
}

#[test]
fn wheel_pick_reads_color_in_bw_and_measures_absolute_chroma() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    // Synthetic sRGB stripes: dark red, vivid red of the same HSV saturation, and grey.
    let to_working = SRGB.to_space(&REC2020);
    let image = Rgb32f::from_fn(96, 32, |x, _| {
        let rgb = match x / 32 {
            0 => [0.10, 0.02, 0.02],
            1 => [0.50, 0.10, 0.10],
            _ => [0.5; 3],
        };
        to_working.apply(rgb.map(srgb_to_linear).map(f64::from)).map(|v| v as f32)
    });
    let info = SourceInfo::default();
    s.media.insert_with_info(id, SourceLevel::Thumb, Arc::new(image), info);
    let pick = |s: &mut Session, x| s.execute("grading.pickWheelColor", &json!({"wheel": "shadows", "x": x, "y": 0.5})).unwrap();
    let dark = pick(&mut s, 0.15);
    let bright = pick(&mut s, 0.5);
    let dark_hue = dark["hue"].as_f64().unwrap();
    let dark_sat = dark["sat"].as_f64().unwrap();
    assert!(!(20.0..=340.0).contains(&dark_hue), "red: {dark}");
    assert!(dark_sat > 0.0 && dark_sat < 35.0, "a faint red tint: {dark}");
    assert!(bright["sat"].as_f64().unwrap() > dark_sat, "stronger red: {bright} vs {dark}");
    assert_eq!(pick(&mut s, 0.85), json!({"hue": 0.0, "sat": 0.0}));
    for profile in ["lc.color", "lc.mono", "lc.bw.mono-rich"] {
        let mut bw = (*s.develop_of(id).unwrap()).clone();
        bw.treatment = Treatment::Bw;
        bw.profile.id = profile.into();
        s.set_develop(id, bw, "Black & White").unwrap();
        assert_eq!(pick(&mut s, 0.15), dark);
        let after = s.develop_of(id).unwrap();
        assert_eq!(after.treatment, Treatment::Bw);
        assert_eq!(after.profile.id, profile);
    }
}

#[test]
fn wheel_pick_uses_the_active_denoise_mix() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    // Synthetic decoded pixels and denoised pixels whose colors are visibly different.
    let plain = Arc::new(Rgb32f::filled(32, 32, [0.25, 0.04, 0.02]));
    let denoised = Arc::new(Rgb32f::filled(32, 32, [0.02, 0.25, 0.04]));
    let source = DecodedSource { denoised: Some(Arc::new(Twin::new(denoised))), ..DecodedSource::new(plain, Some(SourceInfo::default())) };
    assert!(s.media.insert_source(id, SourceLevel::Thumb, source));
    let args = json!({"wheel": "global", "x": 0.5, "y": 0.5});
    let plain = s.execute("grading.pickWheelColor", &args).unwrap();
    let mut settings = (*s.develop_of(id).unwrap()).clone();
    settings.enhance.denoise = 100.0;
    settings.enhance.denoise_on = Some(true);
    s.set_develop(id, settings, "Denoise").unwrap();
    let corrected = s.execute("grading.pickWheelColor", &args).unwrap();
    assert_ne!(plain["hue"], corrected["hue"]);
}

#[test]
fn reset_all_clears_the_four_wheels_and_keeps_blending_and_balance() {
    let mut s = tinted();
    let before = grading(&s);
    let undo = s.undo.len();
    let w = Wheel::default();
    for params in [json!({}), json!(null), json!({"wheel": null}), json!({"wheel": "all"})] {
        s.execute("grading.resetWheel", &params).unwrap();
        assert_eq!(grading(&s), ColorGrading { shadows: w, midtones: w, highlights: w, global: w, ..before });
        assert_eq!(s.undo.len(), undo + 1);
        s.execute("grading.resetWheel", &json!({"wheel": "midtones"})).unwrap();
        s.execute("grading.resetWheel", &json!({"wheel": "all"})).unwrap();
        assert_eq!(s.undo.len(), undo + 1);
        s.execute("edit.undo", &json!({})).unwrap();
    }
}

#[test]
fn nothing_copied_and_bad_wheel_names_are_errors() {
    let mut s = tinted();
    let before = grading(&s);
    assert!(s.execute("grading.pasteWheel", &json!({"wheel": "shadows"})).is_err(), "nothing copied yet");
    s.execute("grading.copyWheel", &json!({"wheel": "shadows"})).unwrap();
    for command in ["grading.copyWheel", "grading.pasteWheel"] {
        assert!(s.execute(command, &json!({})).is_err(), "{command}");
        assert!(s.execute(command, &json!({"wheel": "all"})).is_err(), "{command}");
    }
    for wheel in [json!("sideways"), json!(3)] {
        assert!(s.execute("grading.resetWheel", &json!({"wheel": wheel})).is_err(), "{wheel}");
    }
    for params in [json!("all"), json!(3), json!(true), json!([])] {
        assert!(matches!(s.execute("grading.resetWheel", &params), Err(EngineError::BadParams { .. })), "{params}");
    }
    assert_eq!(grading(&s), before);
}

#[test]
fn paste_and_reset_leave_a_live_wheel_drag_intact() {
    let mut s = tinted();
    let before = grading(&s);
    let undo = s.undo.len();
    s.execute("grading.copyWheel", &json!({"wheel": "midtones"})).unwrap();
    let drag = s.execute("develop.beginInteraction", &json!({"label": "Shadows"})).unwrap();
    let serial = drag["interaction"].as_u64().unwrap();
    s.execute("develop.set", &json!({"control": "grading.shadows.hue", "value": 250, "interaction": serial})).unwrap();
    let preview = grading(&s);
    assert_ne!(preview, before);

    let commands =
        ["grading.copyWheel", "grading.pasteWheel", "grading.resetWheel", "grading.setWheelColor", "grading.pickWheelColor", "grading.setHueRule"];
    for command in commands {
        assert!(!enabled(&s, command), "{command}");
        assert!(matches!(s.execute(command, &json!({"wheel": "shadows"})), Err(EngineError::Disabled(..))), "{command}");
    }
    assert_eq!(grading(&s), preview);
    assert_eq!(s.interaction_serial(), Some(serial));
    assert_eq!(s.undo.len(), undo);

    s.execute("develop.endInteraction", &json!({"interaction": serial})).unwrap();
    assert_eq!(grading(&s), preview);
    assert_eq!(s.undo.len(), undo + 1);
    for command in commands {
        assert!(enabled(&s, command), "{command}");
    }
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(grading(&s), before);
}

fn hues(s: &Session) -> [f64; 3] {
    let g = grading(s);
    [g.shadows.hue, g.midtones.hue, g.highlights.hue]
}

fn rule(s: &mut Session) -> String {
    s.execute("grading.hueRule", &json!({})).unwrap()["rule"].as_str().unwrap().to_owned()
}

#[test]
fn a_hue_rule_turns_the_other_wheels_with_the_one_that_is_turned() {
    let mut s = tinted();
    let before = grading(&s);
    let undo = s.undo.len();
    // Shadows has the most color, so it keeps its hue
    s.execute("grading.setHueRule", &json!({"rule": "complementary"})).unwrap();
    assert_eq!(hues(&s), [200.0, 20.0, 20.0]);
    assert_eq!(s.undo.len(), undo + 1);
    let edits = [
        ("develop.set", json!({"control": "grading.highlights.hue", "value": 350}), [170.0, 350.0, 350.0]),
        ("develop.adjust", json!({"control": "grading.midtones.hue", "delta": -20}), [150.0, 330.0, 330.0]),
        ("grading.setWheelColor", json!({"wheel": "shadows", "hue": 90, "sat": 30}), [90.0, 270.0, 270.0]),
    ];
    for (command, params, expected) in edits {
        s.execute(command, &params).unwrap();
        assert_eq!(hues(&s), expected, "{command}");
    }
    let now = grading(&s);
    assert_eq!((now.midtones.sat, now.midtones.lum, now.highlights.lum), (before.midtones.sat, before.midtones.lum, before.highlights.lum));
    assert_eq!(now.global, before.global);

    s.execute("grading.setHueRule", &json!({"rule": "triad", "wheel": "midtones"})).unwrap();
    assert_eq!(hues(&s), [150.0, 270.0, 30.0]);
    let undo = s.undo.len();
    s.execute("grading.setHueRule", &json!({"rule": "off"})).unwrap();
    assert_eq!((hues(&s), s.undo.len()), ([150.0, 270.0, 30.0], undo), "off leaves the hues");
    s.execute("develop.set", &json!({"control": "grading.midtones.hue", "value": 10})).unwrap();
    assert_eq!(hues(&s), [150.0, 10.0, 30.0]);
    assert!(s.execute("grading.setHueRule", &json!({"rule": "same", "wheel": "global"})).is_err());
}

#[test]
fn hues_moved_off_their_rule_do_not_jump_back() {
    let mut s = tinted();
    s.execute("grading.setHueRule", &json!({"rule": "analogous", "wheel": "midtones"})).unwrap();
    assert_eq!(hues(&s), [0.0, 30.0, 60.0]);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!((hues(&s), rule(&mut s).as_str()), ([200.0, 30.0, 50.0], "off"));
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(rule(&mut s), "analogous");
    // an edit that names more than one of the hues is taken as given
    s.execute("develop.set", &json!({"values": {"grading.shadows.hue": 5, "grading.highlights.hue": 100}})).unwrap();
    assert_eq!((hues(&s), rule(&mut s).as_str()), ([5.0, 30.0, 100.0], "off"));
    s.execute("develop.set", &json!({"control": "grading.midtones.hue", "value": 40})).unwrap();
    assert_eq!(hues(&s), [5.0, 40.0, 100.0]);
}

/// An edit in a drag that moves the hues off their rule ends the link until the drag does: the wheel dragged after it, also
/// past the hue where the rule fits again, turns no other.
#[test]
fn a_link_that_an_edit_in_a_drag_ends_does_not_come_back_in_it() {
    for (past, committed) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut s = tinted();
        s.execute("grading.setHueRule", &json!({"rule": "same", "wheel": "midtones"})).unwrap();
        let [_, start, _] = hues(&s);
        s.begin_interaction("Hue").unwrap();
        let mut edit = json!({"values": {"grading.shadows.hue": start, "grading.highlights.hue": start + 30.0}});
        // (an edit that names its photos is a step of its own, also in a drag)
        if committed {
            edit["ids"] = json!([s.active().unwrap().0]);
        }
        s.execute("develop.set", &edit).unwrap();
        let steps = if past { vec![start, start + 10.0] } else { vec![start + 10.0] };
        for hue in steps {
            s.execute("develop.set", &json!({"control": "grading.highlights.hue", "value": hue})).unwrap();
        }
        s.end_interaction().unwrap();
        assert_eq!(hues(&s), [start, start, start + 10.0], "past the hue where the rule fits: {past}, committed: {committed}");
    }
}

/// Hues that one edit names are all as given, also when only one of them is another than before.
#[test]
fn an_edit_that_names_several_hues_turns_no_wheel() {
    for named in [false, true] {
        let mut s = tinted();
        s.execute("develop.set", &json!({"control": "grading.midtones.hue", "value": 0})).unwrap();
        s.execute("grading.setHueRule", &json!({"rule": "complementary", "wheel": "midtones"})).unwrap();
        assert_eq!(hues(&s), [180.0, 0.0, 0.0]);
        let mut edit = json!({"values": {"grading.shadows.hue": 0, "grading.midtones.hue": 0, "grading.highlights.hue": 0}});
        if named {
            edit["ids"] = json!([s.active().unwrap().0]);
        }
        for time in ["first", "second"] {
            s.execute("develop.set", &edit).unwrap();
            assert_eq!(hues(&s), [0.0; 3], "{time} time, with ids: {named}");
        }
    }
}

#[test]
fn a_drag_of_a_wheel_keeps_the_link_it_began_with() {
    let drag = |s: &mut Session, highlights: &[i32]| {
        s.execute("develop.beginInteraction", &json!({"label": "Highlights Grading"})).unwrap();
        for hue in highlights {
            s.execute("develop.set", &json!({"control": "grading.highlights.hue", "value": hue})).unwrap();
        }
        s.execute("develop.endInteraction", &json!({})).unwrap();
        hues(s)
    };
    for previews in [&[70][..], &[60, 70]] {
        let mut s = tinted();
        s.execute("grading.setHueRule", &json!({"rule": "same", "wheel": "midtones"})).unwrap();
        s.execute("develop.set", &json!({"values": {"grading.shadows.hue": 60, "grading.midtones.hue": 60}})).unwrap();
        assert_eq!((hues(&s), rule(&mut s).as_str()), ([60.0, 60.0, 30.0], "off"));
        assert_eq!(drag(&mut s, previews), [60.0, 60.0, 70.0], "passing the others' hue doesn't link them: {previews:?}");
        // a drag that ends on it does, for the next one
        assert_eq!(drag(&mut s, &[60]), [60.0; 3]);
        assert_eq!(drag(&mut s, previews), [70.0; 3], "{previews:?}");
    }
}

#[test]
fn quick_develop_turns_the_wheels_linked_on_each_photo() {
    let mut s = Session::with_demo();
    let linked = s.active().unwrap();
    let other = s.catalog.photos().map(|p| p.id).find(|id| *id != linked).unwrap();
    s.execute("grading.setHueRule", &json!({"rule": "same"})).unwrap();
    let of = |s: &Session, id| {
        let g = s.develop_of(id).unwrap_or_default().grading;
        [g.shadows.hue, g.midtones.hue, g.highlights.hue]
    };
    let before = [linked, other].map(|id| of(&s, id));
    let undo = s.undo.len();
    s.execute("develop.quickAdjust", &json!({"control": "grading.midtones.hue", "delta": 10, "ids": [linked.0, other.0]})).unwrap();
    let [on, off] = before;
    assert_eq!([linked, other].map(|id| of(&s, id)), [on.map(|hue| hue + 10.0), [off[0], off[1] + 10.0, off[2]]]);
    assert_eq!(s.undo.len(), undo + 1);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!([linked, other].map(|id| of(&s, id)), before);
}

#[test]
fn a_linked_wheel_left_without_color_does_not_turn_the_others() {
    let mut s = tinted();
    s.execute("grading.setHueRule", &json!({"rule": "splitComplementary", "wheel": "shadows"})).unwrap();
    let linked = hues(&s);
    let edits = [
        ("grading.setWheelColor", json!({"wheel": "shadows", "hue": 0, "sat": 0})),
        ("grading.resetWheel", json!({"wheel": "midtones"})),
        ("develop.set", json!({"values": {"grading.highlights.hue": 0, "grading.highlights.sat": 0}})),
    ];
    for (command, params) in edits {
        s.execute(command, &params).unwrap();
        assert_eq!(hues(&s), linked, "{command}");
    }
    let g = grading(&s);
    assert_eq!([g.shadows.sat, g.midtones.sat, g.highlights.sat], [0.0; 3]);
    // the saturation of another wheel doesn't say that this one is left without color
    s.execute("develop.set", &json!({"values": {"grading.midtones.hue": linked[1] + 20.0, "grading.global.sat": 20}})).unwrap();
    let turned = linked.map(|hue| (hue + 20.0).rem_euclid(360.0));
    assert!(hues(&s).iter().zip(turned).all(|(now, hue)| (now - hue).abs() < 1e-9), "{:?} from {linked:?}", hues(&s));
}
