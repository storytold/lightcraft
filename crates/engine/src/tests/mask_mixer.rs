//! Engine command coverage for a mask's Color Mixer.

use lightcraft_develop::Mixer;
use serde_json::{Value, json};

use crate::cmd::mask_effects::FIELDS;
use crate::{EngineError, Session};

const SET: &str = "mask.setColorSection";

#[test]
fn color_mixer_replaces_the_target_block_and_follows_history_and_section_visibility() {
    let mut s = Session::with_demo();
    let photo = s.active().unwrap();
    let command = s.commands().into_iter().find(|command| command.id == SET).unwrap();
    assert!(command.enabled && !command.read_only);
    let target = s.execute("mask.add", &json!({"kind": "radial"})).unwrap()["activeMask"].clone();
    let selected = s.execute("mask.add", &json!({"kind": "radial"})).unwrap()["activeMask"].clone();
    let original = s.develop_of(photo).unwrap();

    let mut mixer = Mixer::default();
    mixer.green.sat = 20.0;
    s.execute(SET, &json!({"id": target, "section": "mixer", "value": mixer})).unwrap();
    let before = s.develop_of(photo).unwrap();

    mixer = Mixer::default();
    mixer.red.hue = 150.0;
    mixer.blue.lum = -150.0;
    let result = s.execute(SET, &json!({"id": target, "section": "mixer", "value": mixer})).unwrap();
    let edited = s.develop_of(photo).unwrap();
    assert_eq!(result["activeMask"], selected);
    assert_eq!(edited.mixer, original.mixer);
    assert_eq!(edited.masks[1], original.masks[1]);
    assert_eq!(edited.masks[0].adjust, original.masks[0].adjust);
    assert_eq!(edited.masks[0].mixer.red.hue, 100.0);
    assert_eq!(edited.masks[0].mixer.blue.lum, -100.0);
    assert_eq!(edited.masks[0].mixer.green.sat, 0.0);
    assert_eq!(s.catalog.photo(photo).unwrap().history.last().unwrap().settings.masks[0].mixer, edited.masks[0].mixer);

    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.develop_of(photo).unwrap().masks, before.masks);
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.develop_of(photo).unwrap().masks, edited.masks);

    s.execute("mask.sectionEnabled", &json!({"id": target, "section": "mixer", "enabled": false})).unwrap();
    let hidden = s.develop_of(photo).unwrap();
    assert_eq!(hidden.masks[0].mixer, edited.masks[0].mixer);
    assert!(hidden.masks[0].effective().mixer.is_neutral());
    s.execute("mask.sectionEnabled", &json!({"id": target, "section": "mixer", "enabled": true})).unwrap();
    assert_eq!(s.develop_of(photo).unwrap().masks[0].effective().mixer, edited.masks[0].mixer);

    let preset = s.execute("preset.create", &json!({"name": "Mask color", "groups": ["masks"]})).unwrap();
    s.execute("mask.deleteAll", &json!({})).unwrap();
    s.execute("preset.apply", &json!({"id": preset["id"]})).unwrap();
    assert_eq!(s.develop_of(photo).unwrap().masks[0].mixer, edited.masks[0].mixer);
}

#[test]
fn malformed_mixer_edits_do_not_change_the_mask_or_history() {
    let mut s = Session::with_demo();
    let photo = s.active().unwrap();
    let mut mixer = Mixer::default();
    mixer.red.sat = 30.0;
    let id = s.execute("mask.add", &json!({"kind": "radial"})).unwrap()["activeMask"].clone();
    s.execute(SET, &json!({"id": id, "section": "mixer", "value": mixer})).unwrap();

    let before = s.develop_of(photo).unwrap();
    let commits = s.commits();
    let mut wrong_channel = json!(Mixer::default());
    let red = wrong_channel["red"].as_object_mut().unwrap();
    red.remove("sat");
    red.insert("saturation".into(), json!(0));
    let mut wrong_type = json!(Mixer::default());
    wrong_type["green"]["hue"] = json!("10");
    let value = Mixer::default();
    for params in [
        json!({"section": "mixer", "value": value}),
        json!({"id": id, "value": value}),
        json!({"id": id, "section": "mixer"}),
        json!({"id": null, "section": "mixer", "value": value}),
        json!({"id": "1", "section": "mixer", "value": value}),
        json!({"id": u64::MAX, "section": "mixer", "value": value}),
        json!({"id": u32::MAX, "section": "mixer", "value": value}),
        json!({"id": id, "section": "color", "value": value}),
        json!({"id": id, "section": "mixer", "value": []}),
        json!({"id": id, "section": "mixer", "value": {"red": {"hue": 10}}}),
        json!({"id": id, "section": "mixer", "value": wrong_channel}),
        json!({"id": id, "section": "mixer", "value": wrong_type}),
        Value::Null,
    ] {
        assert!(matches!(s.execute(SET, &params), Err(EngineError::BadParams { cmd, .. }) if cmd == SET), "{params}");
    }
    assert_eq!(s.develop_of(photo).unwrap().masks, before.masks);
    assert_eq!(s.commits(), commits);
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.develop_of(photo).unwrap().masks[0].mixer.is_neutral());
}

#[test]
fn effect_presets_round_trip_a_mixer_only_edit_in_all_and_changed_modes() {
    for fields in ["all", "changed"] {
        let mut s = Session::with_demo();
        let photo = s.active().unwrap();
        let source = s.execute("mask.add", &json!({"kind": "linear"})).unwrap()["activeMask"].clone();
        let mut mixer = Mixer::default();
        mixer.blue.hue = 24.0;
        s.execute(SET, &json!({"id": source, "section": "mixer", "value": mixer})).unwrap();
        s.execute("mask.saveEffect", &json!({"name": "Blue shift", "fields": fields})).unwrap();
        // Native effect files and library preferences use the same serialized effect.
        let saved = serde_json::to_string(&s.mask_effects).unwrap();
        s.mask_effects = serde_json::from_str(&saved).unwrap();

        let target = s.execute("mask.add", &json!({"kind": "radial"})).unwrap()["activeMask"].clone();
        s.execute("mask.adjust", &json!({"id": target, "values": {"exposure": 1.0}})).unwrap();
        s.execute("mask.applyEffect", &json!({"name": "Blue shift", "id": target})).unwrap();
        let d = s.develop_of(photo).unwrap();
        assert_eq!(d.masks[1].mixer, mixer, "{fields}");
        assert_eq!(d.masks[1].adjust.exposure, if fields == "all" { 0.0 } else { 1.0 });

        s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
        assert_eq!(s.develop_of(photo).unwrap().masks[2].mixer, mixer, "the tool remembers the effect");
        s.execute("mask.adjust", &json!({"id": target, "values": {"exposure": 0.0}, "resetMixer": true})).unwrap();
        assert!(s.develop_of(photo).unwrap().masks[1].mixer.is_neutral());
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(s.develop_of(photo).unwrap().masks[1].mixer, mixer);
    }
}

#[test]
fn matching_effect_prefers_full_presets_over_mixer_only_presets() {
    let mut s = Session::with_demo();
    let source = s.execute("mask.add", &json!({"kind": "radial"})).unwrap()["activeMask"].clone();
    s.execute("mask.saveEffect", &json!({"name": "Neutral mixer", "fields": ["mixer"]})).unwrap();

    s.execute("mask.adjust", &json!({"id": source, "values": {"exposure": 1.0}})).unwrap();
    s.execute("mask.saveEffect", &json!({"name": "Full legacy", "fields": FIELDS})).unwrap();
    assert!(s.mask_effects[1].fields.is_empty() && s.mask_effects[1].mixer.is_none());

    let target = s.execute("mask.add", &json!({"kind": "linear"})).unwrap()["activeMask"].clone();
    s.execute("mask.applyEffect", &json!({"name": "Full legacy", "id": target})).unwrap();
    assert_eq!(s.execute("mask.effects", &json!({})).unwrap()["current"], "Full legacy");

    s.execute("mask.saveEffect", &json!({"name": "Full with mixer", "fields": "all"})).unwrap();
    assert_eq!(s.execute("mask.effects", &json!({})).unwrap()["current"], "Full with mixer");
}
