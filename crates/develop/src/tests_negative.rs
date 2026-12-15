//! Convert Negative settings: omitted while default, read leniently, kept in range, and copied
//! with what belongs to one scan (its measurement too).

use serde_json::json;

use crate::presets::{Preset, SettingsGroup, extract_groups};
use crate::*;

fn on() -> DevelopSettings {
    let mut s = DevelopSettings::default();
    s.negative.enabled = true;
    s.negative.preset = "Portra 400".into();
    s.negative.base = Some([0.6, 0.35, 0.15]);
    s.negative.gray = Some([0.4, 0.4, 0.4]);
    s.negative.measured = Some(NegativeMeasurement { base: [0.6, 0.35, 0.15], black: [0.1; 3], white: [0.9; 3], balance: [1.0; 3] });
    s
}

#[test]
fn a_default_negative_is_not_written_and_keeps_the_hash() {
    let s = DevelopSettings::default();
    assert!(s.to_json().get("negative").is_none());
    let mut t = s.clone();
    t.negative.enabled = true;
    assert_ne!(s.hash64(), t.hash64());
}

#[test]
fn a_negative_round_trips() {
    let s = on();
    assert_eq!(DevelopSettings::from_json(&s.to_json()).unwrap(), s);
}

#[test]
fn a_partial_negative_takes_the_defaults_of_the_rest() {
    let s = DevelopSettings::from_json(&json!({"negative": {"enabled": true}})).unwrap();
    assert!(s.negative.enabled);
    assert_eq!((s.negative.range, s.negative.preset.as_str()), (3.0, "Standard"));
}

#[test]
fn untrusted_values_are_kept_in_range() {
    let mut v = on().to_json();
    v["negative"]["range"] = json!(99.0);
    v["negative"]["exposure"] = json!(-40.0);
    v["negative"]["base"] = json!([5.0, -1.0, 0.5]);
    v["negative"]["measured"]["balance"] = json!([100.0, 0.0, 1.0]);
    let n = DevelopSettings::from_untrusted_json(&v).unwrap().negative;
    assert_eq!((n.range, n.exposure), (10.0, -5.0));
    assert_eq!(n.base, Some([1.0, 0.0, 0.5]));
    assert_eq!(n.measured.unwrap().balance, [2.5, 0.4, 1.0]);
}

#[test]
fn a_measurement_without_a_balance_has_none() {
    let s =
        DevelopSettings::from_json(&json!({"negative": {"measured": {"base": [0.6, 0.4, 0.2], "black": [0.5, 0.5, 0.5], "white": [0.1, 0.1, 0.1]}}}))
            .unwrap();
    assert_eq!(s.negative.measured.unwrap().balance, [1.0; 3]);
    assert_eq!(s.negative.sanitized().measured.unwrap().balance, [1.0; 3]);
}

#[test]
fn not_a_number_becomes_the_default() {
    let n = Negative { range: f64::NAN, contrast: f64::INFINITY, gray: Some([f64::NAN, 0.5, 2.0]), ..Negative::default() }.sanitized();
    assert_eq!((n.range, n.contrast, n.gray), (3.0, 0.0, Some([0.0, 0.5, 1.0])));
}

#[test]
fn the_sanitized_ranges_are_the_controls_ranges() {
    for c in controls::CONTROLS.iter().filter(|c| c.id.starts_with("negative.")) {
        let mut s = DevelopSettings::default();
        for v in [c.min - 1e3, c.max + 1e3, f64::NAN] {
            controls::set(&mut s, c.id, v);
            let back = Negative { ..s.negative.clone() }.sanitized();
            assert_eq!(controls::get(&back.into_settings(), c.id), controls::get(&s, c.id), "{}", c.id);
        }
        assert_eq!(controls::get(&DevelopSettings::default(), c.id), Some(c.default), "{} default", c.id);
    }
}

#[test]
fn copying_the_group_carries_the_measurement_to_the_rest_of_a_roll() {
    let copied = extract_groups(&on(), &[SettingsGroup::Negative]);
    let n = &copied["negative"];
    assert_eq!(n["preset"], json!("Portra 400"));
    for k in ["base", "gray", "measured"] {
        assert!(n.get(k).is_some(), "{k} is copied");
    }
}

impl Negative {
    fn into_settings(self) -> DevelopSettings {
        DevelopSettings { negative: self, ..DevelopSettings::default() }
    }
}

#[test]
fn resetting_the_section_switches_the_whole_conversion_off() {
    let mut s = on();
    s.negative.exposure = 2.0;
    s.reset_section(controls::Section::Negative);
    assert_eq!(s.negative, Negative::default());
}

#[test]
fn a_copy_states_the_conversion_even_when_it_is_off_or_has_no_picks() {
    // from a photo that is not a negative: the destination's conversion goes off
    let off = extract_groups(&DevelopSettings::default(), &[SettingsGroup::Negative]);
    assert_eq!(on().merged(&off).unwrap().negative, Negative::default());
    // from a conversion without picks: the destination's picks go
    let mut plain = on();
    plain.negative.base = None;
    plain.negative.gray = None;
    let copied = extract_groups(&plain, &[SettingsGroup::Negative]);
    let pasted = on().merged(&copied).unwrap().negative;
    assert_eq!((pasted.base, pasted.gray), (None, None));
    assert_eq!(pasted.measured, plain.negative.measured);
    // stored JSON stays compact
    assert!(DevelopSettings::default().to_json().get("negative").is_none());
}

#[test]
fn a_preset_from_a_photo_that_is_not_a_negative_leaves_a_conversion_alone() {
    let mut plain = DevelopSettings::default();
    plain.light.exposure = 1.0;
    let groups = SettingsGroup::default_copy();
    let out = Preset::from_settings("p", "P", "User", &plain, &groups).apply(&on(), 1.0);
    assert_eq!(out.negative, on().negative);
    assert_eq!(out.light.exposure, 1.0);
    // one made from a negative carries its conversion
    let out = Preset::from_settings("q", "Q", "User", &on(), &groups).apply(&DevelopSettings::default(), 1.0);
    assert_eq!(out.negative, on().negative);
}

#[test]
fn a_partial_measurement_replaces_the_photos_whole() {
    let s = on();
    let merged = |m: serde_json::Value| s.merged(&json!({"negative": {"measured": m}})).unwrap().negative.measured;
    // a measurement that leaves a level out is none, not the photo's old levels or zeros
    assert_eq!(merged(json!({"base": [0.6, 0.5, 0.4]})), None);
    assert_eq!(merged(json!({})), None);
    // a missing balance is none, and the rest replaces the photo's measurement whole
    let m = merged(json!({"base": [0.6, 0.5, 0.4], "black": [0.5, 0.4, 0.3], "white": [0.0, 0.1, 0.2]})).unwrap();
    assert_eq!((m.base, m.black, m.white, m.balance), ([0.6, 0.5, 0.4], [0.5, 0.4, 0.3], [0.0, 0.1, 0.2], [1.0; 3]));
    assert_eq!(merged(json!(null)), None);
}

#[test]
fn the_default_measure_balance_is_not_written_and_a_scene_one_round_trips() {
    // neutral is the default: a stored conversion keeps its JSON, and so its hash and caches
    let neutral = on();
    assert!(neutral.negative.measure_neutral);
    assert!(neutral.to_json()["negative"].get("measure_neutral").is_none());
    let mut scene = neutral.clone();
    scene.negative.measure_neutral = false;
    assert_eq!(scene.to_json()["negative"]["measure_neutral"], json!(false));
    assert_ne!(scene.hash64(), neutral.hash64());
    assert_eq!(DevelopSettings::from_json(&scene.to_json()).unwrap(), scene);
    // a file that predates the choice reads as neutral
    let old = DevelopSettings::from_json(&json!({"negative": {"enabled": true}})).unwrap();
    assert!(old.negative.measure_neutral);
}

#[test]
fn an_untrusted_measure_balance_is_a_choice_or_the_default() {
    let read = |v: serde_json::Value| {
        DevelopSettings::from_untrusted_json(&json!({"negative": {"enabled": true, "measure_neutral": v}})).map(|s| s.negative.measure_neutral)
    };
    assert!(!read(json!(false)).unwrap());
    assert!(read(json!(true)).unwrap());
    // not a boolean: the settings do not read, so nothing of them is trusted
    assert!(read(json!("scene")).is_err());
    assert!(!Negative { measure_neutral: false, ..Negative::default() }.sanitized().measure_neutral);
}

#[test]
fn copying_the_group_carries_the_measure_balance_both_ways() {
    let mut scene = on();
    scene.negative.measure_neutral = false;
    let copied = extract_groups(&scene, &[SettingsGroup::Negative]);
    assert!(!on().merged(&copied).unwrap().negative.measure_neutral);
    // and a neutral source puts a scene destination back to neutral
    let copied = extract_groups(&on(), &[SettingsGroup::Negative]);
    assert!(scene.merged(&copied).unwrap().negative.measure_neutral);
}

#[test]
fn a_preset_takes_the_measure_balance_with_the_measurement() {
    let mut scene = on();
    scene.negative.measure_neutral = false;
    let groups = SettingsGroup::default_copy();
    let p = Preset::from_settings("p", "P", "User", &scene, &groups);
    let hi = p.apply(&on(), 1.0).negative;
    assert_eq!((hi.measure_neutral, hi.measured), (false, scene.negative.measured));
    // below half amount the photo keeps both its own
    let lo = p.apply(&on(), 0.25).negative;
    assert_eq!((lo.measure_neutral, lo.measured), (true, on().negative.measured));
}

#[test]
fn the_default_measure_border_is_not_written_and_a_stated_one_round_trips() {
    let plain = on();
    assert!(plain.to_json()["negative"].get("measure_border").is_none());
    let mut wide = plain.clone();
    wide.negative.measure_border = 0.2;
    assert_eq!(wide.to_json()["negative"]["measure_border"], json!(0.2));
    assert_ne!(wide.hash64(), plain.hash64());
    assert_eq!(DevelopSettings::from_json(&wide.to_json()).unwrap(), wide);
    // a file that predates the field reads as 8 %
    let old = DevelopSettings::from_json(&json!({"negative": {"enabled": true}})).unwrap();
    assert_eq!(old.negative.measure_border, 0.08);
    // copying states it, so a photo with the default resets the target's
    assert_eq!(plain.to_json_for_merge()["negative"]["measure_border"], json!(0.08));
}

#[test]
fn an_untrusted_measure_border_is_fitted_to_its_range() {
    let read = |v: serde_json::Value| {
        DevelopSettings::from_untrusted_json(&json!({"negative": {"enabled": true, "measure_border": v}})).map(|s| s.negative.measure_border)
    };
    assert_eq!(read(json!(0.3)).unwrap(), 0.3);
    assert_eq!(read(json!(9.0)).unwrap(), 0.45);
    assert_eq!(read(json!(-1.0)).unwrap(), 0.0);
    assert!(read(json!("x")).is_err());
    assert_eq!(Negative { measure_border: f64::NAN, ..Negative::default() }.sanitized().measure_border, 0.08);
}

/// The ids of the Advanced toning controls, with a value off the default for each.
const TONING: [(&str, f64); 11] = [
    ("negative.separation", 20.0),
    ("negative.highlightHue", 45.0),
    ("negative.highlightAmount", 60.0),
    ("negative.highlightReach", 70.0),
    ("negative.shadowHue", 220.0),
    ("negative.shadowAmount", 35.0),
    ("negative.shadowReach", 10.0),
    ("negative.midHue", 120.0),
    ("negative.midAmount", 25.0),
    ("negative.highlightRolloff", 40.0),
    ("negative.shadowRolloff", 80.0),
];

#[test]
fn the_toning_controls_are_not_written_at_their_defaults_and_stated_values_round_trip() {
    let plain = on();
    let negative = plain.to_json()["negative"].clone();
    for (id, _) in TONING {
        let key = id.trim_start_matches("negative.");
        assert!(controls::find(id).is_some(), "{id}");
        // (the JSON keys are snake case)
        assert!(
            negative.as_object().unwrap().keys().all(|k| k.replace('_', "").to_lowercase() != key.to_lowercase()),
            "{id} is written at its default"
        );
    }
    let mut s = plain.clone();
    for (id, v) in TONING {
        assert!(controls::set(&mut s, id, v), "{id}");
        assert_eq!(controls::get(&s, id), Some(v), "{id}");
    }
    assert_ne!(s.hash64(), plain.hash64());
    assert_eq!(DevelopSettings::from_json(&s.to_json()).unwrap(), s);
    // copying states them all, so a photo at the defaults resets the target's
    let copied = s.merged(&plain.to_json_for_merge()).unwrap();
    assert_eq!(copied.negative, plain.negative);
    // a file that predates them reads at the defaults
    let old = DevelopSettings::from_json(&json!({"negative": {"enabled": true}})).unwrap();
    assert_eq!(controls::get(&old, "negative.highlightReach"), Some(30.0));
    assert_eq!(controls::get(&old, "negative.separation"), Some(0.0));
}

#[test]
fn untrusted_toning_values_are_fitted_to_their_ranges() {
    let read = |k: &str, v: serde_json::Value| {
        DevelopSettings::from_untrusted_json(&json!({"negative": {"enabled": true, k: v}})).map(|s| s.negative.sanitized())
    };
    assert_eq!(read("separation", json!(900.0)).unwrap().separation, 50.0);
    assert_eq!(read("highlight_hue", json!(9000.0)).unwrap().highlight_hue, 360.0);
    assert_eq!(read("shadow_amount", json!(-5.0)).unwrap().shadow_amount, 0.0);
    assert_eq!(read("shadow_reach", json!(101.0)).unwrap().shadow_reach, 100.0);
    assert_eq!(read("highlight_rolloff", json!(1e9)).unwrap().highlight_rolloff, 100.0);
    assert!(read("mid_amount", json!("x")).is_err());
    let hostile = Negative { highlight_reach: f64::NAN, mid_hue: f64::INFINITY, separation: f64::NAN, ..Negative::default() }.sanitized();
    assert_eq!((hostile.highlight_reach, hostile.mid_hue, hostile.separation), (30.0, 0.0, 0.0));
}
