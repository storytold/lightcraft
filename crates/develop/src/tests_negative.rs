//! Convert Negative settings: omitted while default, read leniently, kept in range, and copied
//! with what belongs to one scan (its measurement too).

use serde_json::json;

use crate::presets::{Preset, SettingsGroup, extract_groups};
use crate::*;

/// A conversion as stored before Scene Color was the default: measured with Neutral.
fn on() -> DevelopSettings {
    let mut s = DevelopSettings::default();
    s.negative.enabled = true;
    s.negative.measure_neutral = true;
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
    v["negative"]["base"] = json!([5.0, -4.0, 0.5]);
    v["negative"]["measured"]["balance"] = json!([100.0, 0.0, 1.0]);
    let n = DevelopSettings::from_untrusted_json(&v).unwrap().negative;
    assert_eq!((n.range, n.exposure), (10.0, -5.0));
    assert_eq!(n.base, Some([2.0, -1.0, 0.5]));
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
    let n = Negative { range: f64::NAN, contrast: f64::INFINITY, gray: Some([f64::NAN, 0.5, 20.0]), ..Negative::default() }.sanitized();
    assert_eq!((n.range, n.contrast, n.gray), (3.0, 0.0, Some([0.0, 0.5, 2.0])));
}

#[test]
fn a_dynamic_range_is_automatic_until_one_is_set() {
    let mut s = on();
    s.negative.advanced = true;
    assert_eq!(s.negative.stated_range(), None);
    // reading settings from outside does not state it
    let read = DevelopSettings::from_untrusted_json(&s.to_json()).unwrap().merged(&json!({"light": {"exposure": 1.0}})).unwrap();
    assert_eq!(read.negative.stated_range(), None);
    // 3 is the number that means automatic, and can be set all the same: also through JSON
    for v in [3.0, 5.0] {
        assert!(controls::set(&mut s, controls::RANGE, v));
        assert_eq!(s.negative.stated_range(), Some(v));
        assert_eq!(DevelopSettings::from_untrusted_json(&s.to_json()).unwrap().negative.stated_range(), Some(v));
    }
    assert!(controls::reset(&mut s, controls::RANGE));
    assert_eq!(s.negative.stated_range(), None);
    // Simple has none
    controls::set(&mut s, controls::RANGE, 5.0);
    s.negative.advanced = false;
    assert_eq!(s.negative.stated_range(), None);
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
    let copied = extract_groups(&on(), &[SettingsGroup::ConvertNegative, SettingsGroup::NegativeMeasurement]);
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
    let off = extract_groups(&DevelopSettings::default(), &[SettingsGroup::ConvertNegative, SettingsGroup::NegativeMeasurement]);
    assert_eq!(on().merged(&off).unwrap().negative, Negative::default());
    // from a conversion without picks: the destination's picks go
    let mut plain = on();
    plain.negative.base = None;
    plain.negative.gray = None;
    let copied = extract_groups(&plain, &[SettingsGroup::ConvertNegative, SettingsGroup::NegativeMeasurement]);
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
fn a_neutral_measure_balance_is_not_written_and_a_scene_one_round_trips() {
    // a conversion stored while neutral was the default keeps its JSON, and so its hash and caches
    let neutral = on();
    assert!(neutral.negative.measure_neutral);
    assert!(neutral.to_json()["negative"].get("measure_neutral").is_none());
    let mut scene = neutral.clone();
    scene.negative.measure_neutral = false;
    assert_eq!(scene.to_json()["negative"]["measure_neutral"], json!(false));
    assert_ne!(scene.hash64(), neutral.hash64());
    assert_eq!(DevelopSettings::from_json(&scene.to_json()).unwrap(), scene);
    // a file that predates the choice reads as neutral, and a photo with no conversion starts with scene color
    let old = DevelopSettings::from_json(&json!({"negative": {"enabled": true}})).unwrap();
    assert!(old.negative.measure_neutral);
    assert!(!DevelopSettings::from_json(&json!({})).unwrap().negative.measure_neutral);
}

#[test]
fn a_partial_measurement_without_its_balance_choice_is_a_neutral_one() {
    // a preset or a merge from before the choice, on a photo that never had a conversion
    let m = on().negative.measured;
    let partial = json!({"negative": {"enabled": true, "measured": m}});
    let fresh = DevelopSettings::default();
    let preset = Preset { id: "p".into(), name: "P".into(), group: "G".into(), settings: partial.clone(), favorite: false, builtin: false };
    for n in [fresh.merged(&partial).unwrap().negative, preset.apply(&fresh, 1.0).negative, preset.apply(&fresh, 0.75).negative] {
        assert_eq!((n.measure_neutral, n.measured), (true, m));
    }
    // without a measurement the photo's own choice stands
    assert!(!fresh.merged(&json!({"negative": {"enabled": true}})).unwrap().negative.measure_neutral);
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
    let copied = extract_groups(&scene, &[SettingsGroup::ConvertNegative, SettingsGroup::NegativeMeasurement]);
    assert!(!on().merged(&copied).unwrap().negative.measure_neutral);
    // and a neutral source puts a scene destination back to neutral
    let copied = extract_groups(&on(), &[SettingsGroup::ConvertNegative, SettingsGroup::NegativeMeasurement]);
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
    assert_eq!(old.negative.measure_border, DEFAULT_MEASURE_BORDER);
    // copying states it, so a photo with the default resets the target's
    assert_eq!(plain.to_json_for_merge()["negative"]["measure_border"], json!(DEFAULT_MEASURE_BORDER));
}

/// A measurement that comes without a border was made at the default one: merging it must not leave it with
/// the border of the photo it lands on.
#[test]
fn a_merged_measurement_without_a_border_comes_with_the_default_border() {
    let mut wide = on();
    wide.negative.measure_border = 0.2;
    let m = NegativeMeasurement { base: [0.7, 0.4, 0.2], black: [0.2; 3], white: [0.8; 3], balance: [1.0; 3] };
    let merged = wide.merged(&json!({"negative": {"measured": m}})).unwrap().negative;
    assert_eq!((merged.measured, merged.measure_border), (Some(m), DEFAULT_MEASURE_BORDER));
    // one that states its border keeps it, and a partial without a measurement leaves the border alone
    let stated = wide.merged(&json!({"negative": {"measured": m, "measure_border": 0.3}})).unwrap().negative;
    assert_eq!(stated.measure_border, 0.3);
    assert_eq!(wide.merged(&json!({"negative": {"exposure": 1.0}})).unwrap().negative.measure_border, 0.2);
}

#[test]
fn an_untrusted_measure_border_is_fitted_to_its_range() {
    let read = |v: serde_json::Value| {
        DevelopSettings::from_untrusted_json(&json!({"negative": {"enabled": true, "measure_border": v}})).map(|s| s.negative.measure_border)
    };
    let inside = read(json!(0.3)).unwrap();
    assert_eq!(inside, 0.3, "a value in range is kept");
    let (high, low) = (read(json!(9.0)).unwrap(), read(json!(-1.0)).unwrap());
    assert!(high > inside && high < 9.0, "too wide is brought back to the widest border: {high}");
    assert!((0.0..inside).contains(&low), "negative is brought back to no border: {low}");
    assert!(read(json!("x")).is_err());
    assert_eq!(Negative { measure_border: f64::NAN, ..Negative::default() }.sanitized().measure_border, DEFAULT_MEASURE_BORDER);
}

#[test]
fn the_conversion_and_the_measurement_are_two_groups() {
    let (conversion, measurement) = (SettingsGroup::ConvertNegative, SettingsGroup::NegativeMeasurement);
    let keys = |g| -> Vec<String> { extract_groups(&on(), &[g])["negative"].as_object().unwrap().keys().cloned().collect() };
    let (c, m) = (keys(conversion), keys(measurement));
    assert!(c.iter().all(|k| !m.contains(k)), "no key in both: {c:?} {m:?}");
    assert!(c.contains(&"preset".to_string()) && c.contains(&"base".to_string()), "{c:?}");
    assert!(m.contains(&"measured".to_string()) && m.contains(&"measure_neutral".to_string()) && m.contains(&"measure_border".to_string()), "{m:?}");
    assert!(!c.contains(&"measured".to_string()));
    // together they are what the one group was
    assert_eq!(extract_groups(&on(), &[conversion, measurement]), extract_groups(&on(), &[SettingsGroup::Negative]));
    // pasting the conversion keeps the photo's own measurement
    let mut target = DevelopSettings::default();
    target.negative.measured = Some(NegativeMeasurement { base: [0.5; 3], black: [0.2; 3], white: [0.8; 3], balance: [1.0; 3] });
    target.negative.measure_border = 0.2;
    let pasted = target.merged(&extract_groups(&on(), &[conversion])).unwrap().negative;
    assert_eq!((pasted.measured, pasted.measure_border), (target.negative.measured, 0.2));
    assert_eq!(pasted.preset, "Portra 400");
}

#[test]
fn the_old_group_name_means_both_new_ones() {
    let old: Vec<SettingsGroup> = serde_json::from_value(json!(["negative", "light"])).unwrap();
    assert_eq!(SettingsGroup::expanded(&old), [SettingsGroup::ConvertNegative, SettingsGroup::NegativeMeasurement, SettingsGroup::Light]);
    assert!(!SettingsGroup::ALL.contains(&SettingsGroup::Negative));
    assert!(SettingsGroup::default_copy().contains(&SettingsGroup::ConvertNegative));
    assert!(SettingsGroup::default_copy().contains(&SettingsGroup::NegativeMeasurement));
}

#[test]
fn a_preset_from_an_unconverted_photo_keeps_its_measurement_and_no_conversion() {
    let mut s = on();
    s.negative.enabled = false;
    let measured = crate::presets::preset_settings(&s, &[SettingsGroup::NegativeMeasurement]);
    let keys: Vec<&str> = measured["negative"].as_object().unwrap().keys().map(String::as_str).collect();
    assert!(keys.contains(&"measured") && !keys.contains(&"enabled"), "{keys:?}");
    assert!(crate::presets::preset_settings(&s, &[SettingsGroup::ConvertNegative]).get("negative").is_none());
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
    // a hue goes round the circle rather than stopping at its end
    assert_eq!(read("highlight_hue", json!(9100.0)).unwrap().highlight_hue, 100.0);
    assert_eq!(read("shadow_hue", json!(400.0)).unwrap().shadow_hue, 40.0);
    assert_eq!(read("mid_hue", json!(-30.0)).unwrap().mid_hue, 330.0);
    assert_eq!(read("mid_hue", json!(360.0)).unwrap().mid_hue, 360.0);
    assert_eq!(read("shadow_amount", json!(-5.0)).unwrap().shadow_amount, 0.0);
    assert_eq!(read("shadow_reach", json!(101.0)).unwrap().shadow_reach, 100.0);
    assert_eq!(read("highlight_rolloff", json!(1e9)).unwrap().highlight_rolloff, 100.0);
    assert!(read("mid_amount", json!("x")).is_err());
    let hostile = Negative { highlight_reach: f64::NAN, mid_hue: f64::INFINITY, separation: f64::NAN, ..Negative::default() }.sanitized();
    assert_eq!((hostile.highlight_reach, hostile.mid_hue, hostile.separation), (30.0, 0.0, 0.0));
}
