//! Mask effect presets end to end: managing them (rename, update, duplicate, delete, stars,
//! groups), applying (several masks, other photos, new masks remembering the effect), saving
//! some sliders, and importing Lightroom / Camera Raw local presets from folders and zips.

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::Session;

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-effects-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A Lightroom local preset (synthetic values) in the Lua shape Lightroom writes.
fn lr_local(title: &str, value: &str) -> String {
    format!(
        "s = {{\n\tid = \"0\",\n\tinternalName = \"{title}\",\n\ttitle = \"{title}\",\n\ttype = \"LocalizedAdjustmentPreset\",\n\tvalue = {{\n{value}\n\t}},\n\tversion = 0,\n}}"
    )
}

const ZERO: &str = "\t\texposure2012 = 0,\n\t\ttoningHue = 240,\n\t\ttoningSaturation = 0,";

fn names(v: &Value) -> Vec<String> {
    v["effects"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap().to_string()).collect()
}

fn mask_adjust(s: &Session, id: u32) -> lightcraft_develop::LocalAdjustments {
    s.develop_of(s.active().unwrap()).unwrap().masks.iter().find(|m| m.id == id).unwrap().adjust
}

fn with_effect(s: &mut Session, name: &str, values: Value) {
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    s.execute("mask.adjust", &json!({"values": values})).unwrap();
    s.execute("mask.saveEffect", &json!({"name": name})).unwrap();
    s.execute("mask.delete", &json!({})).unwrap();
}

#[test]
fn sky_effect_is_remembered_for_sam_masks_and_background_results() {
    let mut s = Session::with_demo();
    with_effect(&mut s, "Dark sky", json!({"exposure": -1}));
    let seg = lightcraft_develop::SegMask::from_logits(4, &[8.0; 16]);
    s.execute("mask.add", &json!({"kind": "sky", "seg": seg})).unwrap();
    s.execute("mask.applyEffect", &json!({"name": "Dark sky"})).unwrap();
    assert_eq!(s.mask_tool_effects.get("sky").map(String::as_str), Some("Dark sky"));
    for kind in ["sky", "prompt"] {
        // Background SAM results are committed as stored Prompt shapes.
        s.execute("mask.add", &json!({"kind": kind, "text": "sky", "seg": seg})).unwrap();
        assert_eq!(mask_adjust(&s, s.active_mask.unwrap()).exposure, -1.0);
    }
}

#[test]
fn managing_effects() {
    let mut s = Session::with_demo();
    with_effect(&mut s, "Lift", json!({"shadows": 30}));
    with_effect(&mut s, "Dark", json!({"exposure": -1}));
    // rename (not onto another one's name)
    assert!(s.execute("mask.renameEffect", &json!({"name": "lift", "to": "dark"})).is_err());
    assert!(s.execute("mask.renameEffect", &json!({"name": "nope", "to": "x"})).is_err());
    let v = s.execute("mask.renameEffect", &json!({"name": "lift", "to": "Lift Shadows"})).unwrap();
    assert_eq!(names(&v), ["Lift Shadows", "Dark"]);
    // duplicate: "<name> copy", then "<name> copy 2"
    let v = s.execute("mask.duplicateEffect", &json!({"name": "Dark"})).unwrap();
    assert_eq!(v["name"], "Dark copy");
    let v = s.execute("mask.duplicateEffect", &json!({"name": "Dark"})).unwrap();
    assert_eq!(v["name"], "Dark copy 2");
    assert!(s.execute("mask.duplicateEffect", &json!({"name": "Dark", "to": "dark copy"})).is_err());
    // stars and groups
    s.execute("mask.favoriteEffect", &json!({"name": "Dark copy"})).unwrap();
    assert!(s.mask_effects[2].favorite);
    s.execute("mask.favoriteEffect", &json!({"name": "Dark copy"})).unwrap();
    assert!(!s.mask_effects[2].favorite, "toggles");
    s.execute("mask.setEffectGroup", &json!({"names": ["Dark", "Dark copy"], "group": "Burn"})).unwrap();
    s.execute("mask.setEffectGroup", &json!({"name": "Dark copy 2", "group": "burn"})).unwrap();
    assert_eq!(s.mask_effects[3].group, "Burn", "an existing group's spelling wins");
    let v = s.execute("mask.effects", &json!({})).unwrap();
    assert_eq!(v["groups"], json!([{"name": "", "effects": ["Lift Shadows"]}, {"name": "Burn", "effects": ["Dark", "Dark copy", "Dark copy 2"]}]));
    s.execute("mask.renameEffectGroup", &json!({"group": "BURN", "to": "Darken"})).unwrap();
    assert!(s.mask_effects.iter().skip(1).all(|e| e.group == "Darken"));
    assert!(s.execute("mask.renameEffectGroup", &json!({"group": "Burn", "to": "x"})).is_err());
    // update with the selected mask's sliders
    s.execute("mask.add", &json!({"kind": "linear"})).unwrap();
    s.execute("mask.adjust", &json!({"values": {"exposure": -2, "clarity": 10}})).unwrap();
    s.execute("mask.updateEffect", &json!({"name": "Dark"})).unwrap();
    let dark = &s.mask_effects[1];
    assert_eq!((dark.adjust.exposure, dark.adjust.clarity, dark.group.as_str()), (-2.0, 10.0, "Darken"));
    // delete several (the menu asks first)
    s.execute("mask.deleteEffect", &json!({"names": ["Dark copy", "Dark copy 2"]})).unwrap();
    assert!(s.execute("mask.deleteEffect", &json!({"names": ["Dark", "gone"]})).is_err(), "nothing deleted when one is missing");
    assert_eq!(s.mask_effects.len(), 2);
    for bad in [json!({}), json!({"name": ""}), json!({"name": 3}), json!({"names": [1, 2]})] {
        assert!(s.execute("mask.deleteEffect", &bad).is_err(), "{bad}");
        assert!(s.execute("mask.favoriteEffect", &bad).is_err());
    }
}

#[test]
fn saving_some_sliders_and_amount() {
    let mut s = Session::with_demo();
    s.execute("mask.add", &json!({"kind": "brush"})).unwrap();
    s.execute("mask.adjust", &json!({"values": {"shadows": 25, "texture": -10, "amount": 60}})).unwrap();
    s.execute("mask.saveEffect", &json!({"name": "Only", "fields": "changed", "amount": true, "brush": {"size": 0.1, "flow": 40}})).unwrap();
    let e = &s.mask_effects[0];
    assert_eq!(e.fields, ["shadows", "texture"]);
    assert!(e.with_amount);
    assert_eq!(e.brush.map(|b| (b.size, b.flow)), Some((0.1, 40.0)));
    s.execute("mask.saveEffect", &json!({"name": "Pick", "fields": ["exposure", "bogus"]})).unwrap();
    assert_eq!(s.mask_effects[1].fields, ["exposure"]);
    for bad in [
        json!({"name": "x", "fields": []}),
        json!({"name": "x", "fields": 3}),
        json!({"name": "x", "fields": "some"}),
        json!({"name": "x", "brush": 7}),
    ] {
        assert!(s.execute("mask.saveEffect", &bad).is_err(), "{bad}");
    }
    // applying a partial effect leaves the other sliders and sets Amount; it brings its brush
    s.execute("mask.adjust", &json!({"values": {"shadows": 0, "texture": 0, "clarity": 50, "amount": 100}})).unwrap();
    let mid = s.active_mask.unwrap();
    let r = s.execute("mask.applyEffect", &json!({"name": "only"})).unwrap();
    assert_eq!(r["brush"]["flow"], 40.0);
    let a = mask_adjust(&s, mid);
    assert_eq!((a.shadows, a.texture, a.clarity, a.amount), (25.0, -10.0, 50.0, 60.0));
    // a mask that changes nothing has nothing to save as "changed"
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    assert!(s.execute("mask.saveEffect", &json!({"name": "Empty", "fields": "changed"})).is_err());
}

#[test]
fn local_grain_is_clamped_and_carried_by_effects() {
    let mut s = Session::with_demo();
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    let mid = s.active_mask.unwrap();
    s.execute("mask.adjust", &json!({"values": {"grain": 250}})).unwrap();
    assert_eq!(mask_adjust(&s, mid).grain, 100.0);
    s.execute("mask.adjust", &json!({"values": {"grain": -5}})).unwrap();
    assert_eq!(mask_adjust(&s, mid).grain, 0.0);
    s.execute("mask.adjust", &json!({"values": {"grain": 40, "exposure": 0.5}})).unwrap();
    // saved as "changed", the effect lists Grain; a full preset applies it too
    s.execute("mask.saveEffect", &json!({"name": "Grainy", "fields": "changed"})).unwrap();
    assert_eq!(s.mask_effects[0].fields, ["exposure", "grain"]);
    s.execute("mask.saveEffect", &json!({"name": "Only grain", "fields": ["grain"]})).unwrap();
    // a fresh mask has no `grain` in its JSON: the effect still sets it, and a partial one touches nothing else
    s.execute("mask.add", &json!({"kind": "linear"})).unwrap();
    let fresh = s.active_mask.unwrap();
    assert_eq!(mask_adjust(&s, fresh).grain, 0.0);
    s.execute("mask.applyEffect", &json!({"name": "Only grain", "remember": false})).unwrap();
    let a = mask_adjust(&s, fresh);
    assert_eq!((a.grain, a.exposure), (40.0, 0.0));
    s.execute("mask.adjust", &json!({"values": {"grain": 0}})).unwrap();
    s.execute("mask.applyEffect", &json!({"name": "Grainy", "remember": false})).unwrap();
    let a = mask_adjust(&s, fresh);
    assert_eq!((a.grain, a.exposure), (40.0, 0.5));
    // and an effect whose only change is the grain is not empty
    assert!(!s.mask_effects[1].is_empty());
}

fn mask_sections(s: &Session, id: u32) -> Vec<String> {
    s.develop_of(s.active().unwrap()).unwrap().masks.iter().find(|m| m.id == id).unwrap().disabled_sections.clone()
}

#[test]
fn mask_grading_updates_only_its_target_and_undoes_the_whole_edit() {
    let mut s = Session::with_demo();
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    let first = s.active_mask.unwrap();
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    let photo = s.active().unwrap();
    let before = s.develop_of(photo).unwrap();
    let values = json!({"grading.shadows.hue": 220, "grading.shadows.sat": 160, "grading.blending": 70});
    s.execute("mask.grading.set", &json!({"id": first, "values": values})).unwrap();
    let edited = s.develop_of(photo).unwrap();
    let grade = edited.masks.iter().find(|m| m.id == first).unwrap().grading;
    assert_eq!((grade.shadows.hue, grade.shadows.sat, grade.blending), (220.0, 100.0, 70.0));
    assert_eq!(edited.grading, before.grading);
    assert!(edited.masks.iter().filter(|m| m.id != first).all(|m| m.grading.is_default()));
    assert!(s.execute("mask.grading.set", &json!({"id": first, "values": {"grading.balance": 50, "light.exposure": 2}})).is_err());
    assert_eq!(s.develop_of(photo).unwrap(), edited);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.develop_of(photo).unwrap(), before);
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.develop_of(photo).unwrap(), edited);
}

#[test]
fn mask_section_eyes_toggle_with_undo_and_travel_with_the_mask() {
    let mut s = Session::with_demo();
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    let mid = s.active_mask.unwrap();
    s.execute("mask.adjust", &json!({"values": {"exposure": 1.0}})).unwrap();
    assert!(mask_sections(&s, mid).is_empty());
    // off (defaults to the active mask), on again, toggle; the values are never touched
    s.execute("mask.sectionEnabled", &json!({"section": "tone", "enabled": false})).unwrap();
    assert_eq!(mask_sections(&s, mid), ["tone"]);
    assert_eq!(mask_adjust(&s, mid).exposure, 1.0);
    s.execute("mask.sectionEnabled", &json!({"id": mid, "section": "tone", "enabled": false})).unwrap();
    assert_eq!(mask_sections(&s, mid), ["tone"], "off twice stays one entry");
    s.execute("mask.sectionEnabled", &json!({"section": "tone", "enabled": true})).unwrap();
    assert!(mask_sections(&s, mid).is_empty());
    s.execute("mask.sectionEnabled", &json!({"section": "pointColor"})).unwrap();
    assert_eq!(mask_sections(&s, mid), ["pointColor"], "no `enabled` toggles");
    // one undo step each
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(mask_sections(&s, mid).is_empty());
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(mask_sections(&s, mid), ["pointColor"]);
    // unknown section / mask: an error listing the valid names, nothing changed
    let e = s.execute("mask.sectionEnabled", &json!({"section": "bogus", "enabled": false})).unwrap_err().to_string();
    assert!(e.contains("tone") && e.contains("pointColor") && e.contains("detail"), "{e}");
    assert!(s.execute("mask.sectionEnabled", &json!({"enabled": false})).is_err());
    assert!(s.execute("mask.sectionEnabled", &json!({"id": 999, "section": "tone"})).is_err());
    // a value that is not a boolean is refused, not read as a toggle
    for bad in [json!("false"), json!(0), json!(1), json!([])] {
        let e = s.execute("mask.sectionEnabled", &json!({"section": "tone", "enabled": bad})).unwrap_err().to_string();
        assert!(e.contains("enabled"), "{e}");
    }
    assert_eq!(mask_sections(&s, mid), ["pointColor"]);
    // null is the same as absent: it toggles
    s.execute("mask.sectionEnabled", &json!({"section": "tone", "enabled": null})).unwrap();
    assert_eq!(mask_sections(&s, mid), ["pointColor", "tone"]);
    s.execute("mask.sectionEnabled", &json!({"section": "tone", "enabled": true})).unwrap();
    assert_eq!(mask_sections(&s, mid), ["pointColor"]);
    // a synced mask keeps its disabled sections
    s.execute("mask.sectionEnabled", &json!({"section": "effects", "enabled": false})).unwrap();
    let active = s.active().unwrap().0;
    let other_id = s.catalog.photos().map(|p| p.id.0).find(|id| *id != active).unwrap();
    let ids = [active, other_id];
    s.execute("library.select", &json!({"ids": ids, "active": active})).unwrap();
    s.execute("develop.sync", &json!({"groups": ["masks"]})).unwrap();
    let other = s.develop_of(lightcraft_catalog::PhotoId(ids[1])).unwrap();
    let synced = other.masks.iter().find(|m| m.disabled_sections == ["pointColor", "effects"]);
    assert!(synced.is_some_and(|m| m.adjust.exposure == 1.0), "{:?}", other.masks);
}

#[test]
fn applying_to_several_masks_and_photos_is_one_undo_step() {
    let mut s = Session::with_demo();
    with_effect(&mut s, "Bright", json!({"exposure": 1}));
    let ids: Vec<u64> = s.catalog.photos().take(2).map(|p| p.id.0).collect();
    s.execute("library.select", &json!({"ids": ids, "active": ids[0]})).unwrap();
    for _ in 0..2 {
        s.execute("mask.add", &json!({"kind": "radial", "name": "Face"})).unwrap();
    }
    s.execute("mask.add", &json!({"kind": "linear", "name": "Sky"})).unwrap();
    let all: Vec<u32> = s.develop_of(s.active().unwrap()).unwrap().masks.iter().map(|m| m.id).collect();
    let face = all[all.len() - 3];
    s.execute("mask.applyEffect", &json!({"name": "Bright", "ids": [face, all[all.len() - 2]], "remember": false})).unwrap();
    assert_eq!(mask_adjust(&s, face).exposure, 1.0);
    assert_eq!(mask_adjust(&s, *all.last().unwrap()).exposure, 0.0, "only the masks named");
    assert!(s.execute("mask.applyEffect", &json!({"name": "Bright", "ids": [999]})).is_err());
    assert!(s.execute("mask.applyEffect", &json!({"name": "Bright", "ids": []})).is_err());
    s.execute("mask.applyEffect", &json!({"name": "Bright", "all": true, "remember": false})).unwrap();
    assert_eq!(mask_adjust(&s, *all.last().unwrap()).exposure, 1.0);
    // the other selected photo's "Face" mask gets the effect too, in the same undo step
    s.execute("library.select", &json!({"ids": ids, "active": ids[1]})).unwrap();
    s.execute("mask.add", &json!({"kind": "radial", "name": "face"})).unwrap();
    s.execute("mask.add", &json!({"kind": "radial", "name": "Other"})).unwrap();
    s.execute("library.select", &json!({"ids": ids, "active": ids[0]})).unwrap();
    with_effect(&mut s, "Warm", json!({"temp": 20}));
    let r = s.execute("mask.applyEffect", &json!({"name": "Warm", "id": face, "photos": "selected", "remember": false})).unwrap();
    assert_eq!(r["photos"], 2);
    let other = s.develop_of(lightcraft_catalog::PhotoId(ids[1])).unwrap();
    assert_eq!(other.masks.iter().map(|m| m.adjust.temp).collect::<Vec<_>>(), [20.0, 0.0]);
    s.execute("edit.undo", &json!({})).unwrap();
    let other = s.develop_of(lightcraft_catalog::PhotoId(ids[1])).unwrap();
    assert_eq!(other.masks[0].adjust.temp, 0.0, "undone on every photo");
    assert_eq!(mask_adjust(&s, face).temp, 0.0);
}

#[test]
fn new_masks_start_with_the_last_effect_of_their_tool() {
    let mut s = Session::with_demo();
    with_effect(&mut s, "Dodge", json!({"exposure": 0.5}));
    with_effect(&mut s, "Grad", json!({"highlights": -40}));
    s.execute("mask.add", &json!({"kind": "brush"})).unwrap();
    s.execute("mask.applyEffect", &json!({"name": "Dodge"})).unwrap();
    s.execute("mask.add", &json!({"kind": "linear"})).unwrap();
    s.execute("mask.applyEffect", &json!({"name": "Grad"})).unwrap();
    assert_eq!(s.execute("mask.effects", &json!({})).unwrap()["toolEffects"], json!({"brush": "Dodge", "linear": "Grad"}));
    // a new brush mask (painted with no mask selected) starts as Dodge, a new gradient as Grad
    s.execute("mask.select", &json!({"id": null})).unwrap();
    s.execute("mask.brushStroke", &json!({"points": [[0.2, 0.2], [0.3, 0.3]]})).unwrap();
    assert_eq!(mask_adjust(&s, s.active_mask.unwrap()).exposure, 0.5);
    s.execute("mask.add", &json!({"kind": "linear"})).unwrap();
    assert_eq!(mask_adjust(&s, s.active_mask.unwrap()).highlights, -40.0);
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    assert_eq!(mask_adjust(&s, s.active_mask.unwrap()).exposure, 0.0, "radial has none");
    // set / clear explicitly; renaming and deleting the effect follow
    s.execute("mask.toolEffect", &json!({"tool": "radial", "name": "dodge"})).unwrap();
    assert!(s.execute("mask.toolEffect", &json!({"tool": "radial", "name": "nope"})).is_err());
    s.execute("mask.renameEffect", &json!({"name": "Dodge", "to": "Dodge 2"})).unwrap();
    assert_eq!(s.mask_tool_effects.get("brush").map(String::as_str), Some("Dodge 2"));
    s.execute("mask.deleteEffect", &json!({"name": "Dodge 2"})).unwrap();
    assert!(!s.mask_tool_effects.contains_key("brush") && !s.mask_tool_effects.contains_key("radial"));
    s.execute("mask.toolEffect", &json!({"tool": "linear"})).unwrap();
    assert!(s.mask_tool_effects.is_empty());
}

#[test]
fn lightroom_folder_import_groups_by_dividers_and_round_trips() {
    let lib = temp_dir("folder");
    let src = lib.join("Local Adjustment Presets");
    std::fs::create_dir_all(src.join("Kit")).unwrap();
    let files: [(&str, String); 7] = [
        ("01 Burn.lrtemplate", lr_local("01 Burn", "\t\texposure2012 = -0.25,")),
        ("10 ----- DETAIL ----- 10.lrtemplate", lr_local("10 ----- DETAIL ----- 10", ZERO)),
        ("12 Sky.lrtemplate", lr_local("12 Sky | Cloud", "\t\thighlights2012 = -1,\n\t\tgrain = 0.06,")),
        ("20 ----- RETOUCHING ----- 20.lrtemplate", lr_local("20 ----- RETOUCHING ----- 20", ZERO)),
        ("21 Skin.lrtemplate", lr_local("21 Skin", "\t\tclarity2012 = -1,\n\t\tsharpness = -0.25,")),
        ("Kit/Glow.lrtemplate", lr_local("Glow", "\t\tdehaze = -0.2,")),
        ("Look.lrtemplate", "s = { title = \"Look\", type = \"Develop\", value = { settings = { Exposure2012 = 0.5 } } }".to_string()),
    ];
    for (f, text) in &files {
        std::fs::write(src.join(f), text).unwrap();
    }
    std::fs::write(src.join("broken.lrtemplate"), "s = { type = \"LocalizedAdjustmentPreset\", value = 5 }").unwrap();
    {
        let mut s = Session::new().with_fs();
        s.open_library(&lib, true).unwrap();
        // an earlier import that kept the dividers as effects
        s.mask_effects.push(crate::cmd::mask_effects::MaskEffect { name: "10 ----- DETAIL ----- 10".into(), ..Default::default() });
        let r = s.execute("preset.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
        assert_eq!(r["imported"].as_array().unwrap().len(), 1, "the develop template stays a develop preset");
        assert_eq!(r["effectDividers"].as_array().unwrap().len(), 2);
        assert_eq!(r["failed"].as_array().unwrap().len(), 1, "{r}");
        let groups: Vec<(String, String)> = s.mask_effects.iter().map(|e| (e.name.clone(), e.group.clone())).collect();
        assert_eq!(
            groups,
            [
                ("01 Burn".to_string(), "".to_string()),
                ("12 Sky | Cloud".into(), "Detail".into()),
                ("21 Skin".into(), "Retouching".into()),
                ("Glow".into(), "Kit".into()),
            ],
            "the old divider effect is gone; folders and dividers give groups"
        );
        let sky = &r["effects"].as_array().unwrap().iter().find(|e| e["name"] == "12 Sky | Cloud").unwrap()["unmapped"];
        assert_eq!(sky, &json!([]), "grain is a local slider now");
        // the effects' own import: a dry run changes nothing
        let r = s.execute("mask.importEffects", &json!({"path": src.to_string_lossy(), "dryRun": true, "group": "X"})).unwrap();
        assert_eq!(r["imported"].as_array().unwrap().len(), 4);
        assert!(s.mask_effects.iter().all(|e| e.group != "X"));
        // export one group, everything; re-import keeps groups, stars and the grain
        s.execute("mask.favoriteEffect", &json!({"name": "21 Skin"})).unwrap();
        let out = lib.join("backup.lceffect");
        let r = s.execute("mask.exportEffects", &json!({"path": out.to_string_lossy(), "group": "retouching"})).unwrap();
        assert_eq!(r["count"], 1);
        assert!(s.execute("mask.exportEffects", &json!({"path": out.to_string_lossy(), "group": "none"})).is_err());
        s.execute("mask.exportEffects", &json!({"path": out.to_string_lossy()})).unwrap();
        let before = s.mask_effects.clone();
        s.execute("mask.deleteEffect", &json!({"names": before.iter().map(|e| e.name.clone()).collect::<Vec<_>>()})).unwrap();
        // through the general import too (File ▸ Import Profiles & Presets…, drag & drop)
        let r = s.execute("preset.import", &json!({"paths": [out.to_string_lossy()]})).unwrap();
        assert_eq!(r["effects"].as_array().unwrap().len(), 4);
        assert_eq!(s.mask_effects, before, "round trip");
        assert!((s.mask_effects[1].adjust.grain - 6.0).abs() < 1e-9, "the grain survives the export");
        s.close_library().unwrap();
    }
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(s.mask_effects.len(), 4, "persisted");
    assert!(s.mask_effects[2].favorite);
    let _ = std::fs::remove_dir_all(&lib);
}

const LOCAL_XMP: &str = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:PresetType="Local" crs:LocalSaturation="-0.5">
 <crs:Name><rdf:Alt><rdf:li xml:lang="x-default">Mute</rdf:li></rdf:Alt></crs:Name>
</rdf:Description></rdf:RDF></x:xmpmeta>"#;

#[test]
fn mask_effect_in_a_zip_does_not_hide_a_damaged_preset() {
    let lib = temp_dir("mixed-zip");
    let path = lib.join("bundle.zip");
    let broken = "Looks/Broken.lcpreset";
    let data = b"{";
    let reason = crate::presets::parse_preset_file(broken, data).unwrap_err();
    let zip = crate::preset_import::tests::zip(&[("Mute.xmp", LOCAL_XMP.as_bytes()), (broken, data)], true);
    std::fs::write(&path, zip).unwrap();
    let mut s = Session::with_demo();
    for dry in [true, false] {
        let r = s.execute("preset.import", &json!({"paths": [path], "dryRun": dry})).unwrap();
        assert_eq!(r["effects"][0]["name"], "Mute", "{r}");
        assert_eq!(r["failed"], json!([[format!("{}/{broken}", path.display()), reason]]));
        assert_eq!(s.mask_effects.is_empty(), dry);
    }
    let _ = std::fs::remove_dir_all(lib);
}

#[test]
fn zips_and_camera_raw_xmp_presets_import() {
    let lib = temp_dir("zip");
    let xmp = LOCAL_XMP;
    let develop_xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="0.5" crs:Name="Bright"/></rdf:RDF></x:xmpmeta>"#;
    let brush = lr_local("Brush A", "\t\tshadows2012 = 0.5,");
    let zip = crate::preset_import::tests::zip(
        &[("Skin Kit/Brush A.lrtemplate", brush.as_bytes()), ("Skin Kit/Mute.xmp", xmp.as_bytes()), ("Looks/Bright.xmp", develop_xmp.as_bytes())],
        true,
    );
    let path = lib.join("bundle.zip");
    std::fs::write(&path, zip).unwrap();
    let mut s = Session::with_demo();
    let r = s.execute("preset.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"].as_array().unwrap().len(), 1, "the develop XMP: {r}");
    assert_eq!(r["effects"].as_array().unwrap().len(), 2);
    assert_eq!(r["failed"], json!([]));
    let got: Vec<(String, String)> = s.mask_effects.iter().map(|e| (e.name.clone(), e.group.clone())).collect();
    assert_eq!(got, [("Brush A".to_string(), "Skin Kit".to_string()), ("Mute".into(), "Skin Kit".into())]);
    assert_eq!(s.mask_effects[1].adjust.saturation, -50.0);
    // the effects' own import reads the zip and a lone XMP; a develop XMP named on its own fails
    let mut s = Session::with_demo();
    let lone = lib.join("Mute.xmp");
    std::fs::write(&lone, xmp).unwrap();
    let dev = lib.join("Bright.xmp");
    std::fs::write(&dev, develop_xmp).unwrap();
    let r = s.execute("mask.importEffects", &json!({"paths": [path.to_string_lossy(), lone.to_string_lossy(), dev.to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"].as_array().unwrap().len(), 3);
    assert_eq!(r["failed"].as_array().unwrap().len(), 1);
    assert_eq!(s.mask_effects.len(), 2, "same names replaced");
    // unreadable things are errors, never panics
    std::fs::write(lib.join("junk.zip"), b"PK\x03\x04\xff\xff").unwrap();
    std::fs::write(lib.join("junk.lceffect"), b"{\"effects\": [{\"name\": \"x\", \"adjust\": {\"exposure\": \"high\"}}]}").unwrap();
    for f in ["junk.zip", "junk.lceffect", "missing.lrtemplate"] {
        let r = s.execute("mask.importEffects", &json!({"path": lib.join(f).to_string_lossy()})).unwrap();
        assert_eq!(r["failed"].as_array().unwrap().len(), 1, "{f}: {r}");
        let _ = s.execute("preset.import", &json!({"paths": [lib.join(f).to_string_lossy()]}));
    }
    assert!(s.execute("mask.importEffects", &json!({})).is_err());
    let _ = std::fs::remove_dir_all(&lib);
}

fn mask_points(s: &Session, id: u32) -> Vec<lightcraft_develop::PointColor> {
    s.develop_of(s.active().unwrap()).unwrap().masks.iter().find(|m| m.id == id).unwrap().point_colors.clone()
}

#[test]
fn mask_point_color_commands_pick_set_delete_clear_and_undo() {
    let mut s = Session::with_demo();
    // the colour the photo's own picker reads there
    let global = s.execute("pointColor.pick", &json!({"x": 0.5, "y": 0.08})).unwrap();
    s.execute("pointColor.delete", &json!({"index": 0})).unwrap();
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    let mid = s.active_mask.unwrap();
    let r = s.execute("mask.pointColor.pick", &json!({"x": 0.5, "y": 0.08})).unwrap();
    assert_eq!(r["index"], 0);
    let picked = mask_points(&s, mid);
    assert_eq!(picked.len(), 1);
    assert!(picked[0].chroma > 0.01, "the sky has colour: {r}");
    // with nothing in between, it is the same colour as the photo's picker
    for k in ["lum", "chroma", "hue"] {
        assert!((r[k].as_f64().unwrap() - global[k].as_f64().unwrap()).abs() < 1e-3, "{k}: {r} vs {global}");
    }
    assert!(s.develop_of(s.active().unwrap()).unwrap().point_colors.is_empty(), "the photo's own samples are untouched");
    // a mask sample sees the colour tools that come before it (the photo's picker neutralizes them)
    s.execute("develop.set", &json!({"control": "color.saturation", "value": 60})).unwrap();
    let boosted = s.execute("mask.pointColor.pick", &json!({"id": mid, "x": 0.5, "y": 0.08})).unwrap();
    assert!(boosted["chroma"].as_f64().unwrap() > r["chroma"].as_f64().unwrap() + 0.005, "{boosted} vs {r}");
    assert_eq!(boosted["index"], 1);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(mask_points(&s, mid).len(), 1, "one undo step per pick");
    // set: the given fields only, clamped to the photo's control ranges, one step
    s.execute("mask.pointColor.set", &json!({"index": 0, "hueShift": 250, "range": -10, "variance": -40})).unwrap();
    let p = &mask_points(&s, mid)[0];
    assert_eq!((p.hue_shift, p.range, p.variance, p.sat_shift, p.hue_range), (100.0, 0.0, -40.0, 0.0, 50.0));
    assert_eq!((p.lum, p.chroma, p.hue), (picked[0].lum, picked[0].chroma, picked[0].hue), "the sampled colour is kept");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(mask_points(&s, mid)[0].hue_shift, 0.0);
    s.execute("edit.redo", &json!({})).unwrap();
    // the cap is 8 per mask
    for _ in 0..7 {
        s.execute("mask.pointColor.pick", &json!({"x": 0.3, "y": 0.5})).unwrap();
    }
    assert_eq!(mask_points(&s, mid).len(), 8);
    assert!(s.execute("mask.pointColor.pick", &json!({"x": 0.3, "y": 0.5})).is_err());
    // delete one, then undo it
    s.execute("mask.pointColor.delete", &json!({"index": 0})).unwrap();
    assert_eq!(mask_points(&s, mid).len(), 7);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(mask_points(&s, mid).len(), 8);
    // clear: all of them, one step
    s.execute("mask.pointColor.clear", &json!({})).unwrap();
    assert!(mask_points(&s, mid).is_empty());
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(mask_points(&s, mid).len(), 8);
    // survives the settings JSON
    let d = (*s.develop_of(s.active().unwrap()).unwrap()).clone();
    assert_eq!(lightcraft_develop::DevelopSettings::from_json(&d.to_json()).unwrap(), d);
}

#[test]
fn mask_point_color_commands_reject_bad_input_and_change_nothing() {
    let mut s = Session::with_demo();
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    let mid = s.active_mask.unwrap();
    s.execute("mask.pointColor.pick", &json!({"x": 0.5, "y": 0.08})).unwrap();
    let before = mask_points(&s, mid);
    for (cmd, args) in [
        ("mask.pointColor.pick", json!({"y": 0.5})),
        ("mask.pointColor.pick", json!({"id": 999, "x": 0.5, "y": 0.5})),
        ("mask.pointColor.set", json!({"hueShift": 10})),
        ("mask.pointColor.set", json!({"index": 0})),
        ("mask.pointColor.set", json!({"index": 3, "hueShift": 10})),
        ("mask.pointColor.set", json!({"index": 0, "hueShift": "a lot"})),
        ("mask.pointColor.set", json!({"id": 999, "index": 0, "hueShift": 10})),
        ("mask.pointColor.delete", json!({"index": 1})),
        ("mask.pointColor.delete", json!({})),
        ("mask.pointColor.clear", json!({"id": 999})),
    ] {
        assert!(s.execute(cmd, &args).is_err(), "{cmd} {args}");
    }
    assert_eq!(mask_points(&s, mid), before);
    // no mask selected and none given
    s.execute("mask.select", &json!({"id": null})).unwrap();
    assert!(s.execute("mask.pointColor.pick", &json!({"x": 0.5, "y": 0.5})).is_err());
    assert!(s.execute("mask.pointColor.clear", &json!({})).is_err());
}

/// The rendered pixel of the active photo at normalized `(x, y)`.
fn rendered_pixel(s: &mut Session, x: f64, y: f64) -> [u8; 4] {
    let id = s.active().unwrap();
    let src = s.source_now(id, crate::media::SourceLevel::Thumb).unwrap();
    let info = s.source_info(id);
    let d = s.develop_of(id).unwrap();
    let image = lightcraft_pipeline::render(&src, &info, &d, &lightcraft_pipeline::RenderRequest::fit(384, 384)).image;
    image.data[(y * image.height as f64) as usize * image.width + (x * image.width as f64) as usize]
}

#[test]
fn a_new_mask_point_color_sample_sees_the_masks_earlier_samples() {
    let apart = |a: &Value, b: &Value| ((a["hue"].as_f64().unwrap() - b["hue"].as_f64().unwrap() + 180.0).rem_euclid(360.0) - 180.0).abs();
    let mut s = Session::with_demo();
    // a mask over the whole frame
    s.execute("mask.add", &json!({"kind": "radial", "rx": 3.0, "ry": 3.0, "feather": 0.0})).unwrap();
    let pick = json!({"x": 0.5, "y": 0.08});
    let first = s.execute("mask.pointColor.pick", &pick).unwrap();
    s.execute("mask.pointColor.set", &json!({"index": 0, "hueShift": 100})).unwrap();
    let second = s.execute("mask.pointColor.pick", &pick).unwrap();
    assert!(apart(&first, &second) > 15.0, "the second sample sees the first one's shift: {first} vs {second}");
    // so adjusting it reaches the pixel it was picked from
    let before = rendered_pixel(&mut s, 0.5, 0.08);
    s.execute("mask.pointColor.set", &json!({"index": 1, "satShift": -100})).unwrap();
    assert_ne!(rendered_pixel(&mut s, 0.5, 0.08), before);
    // the mask's Amount mixes the result of its samples, not what each of them sees
    s.execute("mask.pointColor.delete", &json!({"index": 1})).unwrap();
    s.execute("mask.adjust", &json!({"values": {"amount": 50}})).unwrap();
    let half = s.execute("mask.pointColor.pick", &pick).unwrap();
    assert!(apart(&second, &half) < 2.0, "{second} vs {half}");
}

/// PR #7005: a mask effect edits the masks that are there, so its step (also one previewed in a drag of mask edits,
/// and one that reaches the other selected photos) edits the active photo's masks in place.
#[test]
fn a_mask_effect_edits_the_masks_in_place() {
    let mut s = Session::with_demo();
    with_effect(&mut s, "Bright", json!({"exposure": 1}));
    let ids: Vec<u64> = s.catalog.photos().take(2).map(|p| p.id.0).collect();
    let (a, b) = (lightcraft_catalog::PhotoId(ids[0]), lightcraft_catalog::PhotoId(ids[1]));
    s.execute("library.select", &json!({"ids": ids, "active": ids[0]})).unwrap();
    s.execute("mask.add", &json!({"kind": "radial", "name": "Face"})).unwrap();
    s.execute("develop.beginInteraction", &json!({"label": "Edit Mask"})).unwrap();
    s.execute("mask.adjust", &json!({"values": {"shadows": 20}})).unwrap();
    s.execute("mask.applyEffect", &json!({"name": "Bright", "remember": false})).unwrap();
    s.execute("develop.endInteraction", &json!({})).unwrap();
    assert!(s.undo.last().unwrap().edits_masks_in_place(a), "a drag of a mask edit and an effect");
    s.execute("library.select", &json!({"ids": ids, "active": ids[1]})).unwrap();
    s.execute("mask.add", &json!({"kind": "radial", "name": "Face"})).unwrap();
    s.execute("library.select", &json!({"ids": ids, "active": ids[0]})).unwrap();
    s.execute("mask.applyEffect", &json!({"name": "Bright", "all": true, "photos": "selected", "remember": false})).unwrap();
    let step = s.undo.last().unwrap();
    assert!(step.edits_masks_in_place(a), "the effect on every selected photo");
    assert!(!step.edits_masks_in_place(b), "only the photo the edit was made on counts");
}

/// PR #7005: Auto Sync carries a mask edit by putting the active photo's masks in place of the other selected photos',
/// so the step edits only the active photo's masks in place.
#[test]
fn a_mask_edit_auto_synced_to_another_photo_replaces_its_masks() {
    let mut s = Session::with_demo();
    let ids: Vec<u64> = s.catalog.photos().take(2).map(|p| p.id.0).collect();
    let (a, b) = (lightcraft_catalog::PhotoId(ids[0]), lightcraft_catalog::PhotoId(ids[1]));
    s.execute("library.select", &json!({"ids": ids, "active": ids[0]})).unwrap();
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    let before = s.develop_of(b).unwrap().masks.clone();
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    assert_ne!(s.develop_of(b).unwrap().masks, before, "Auto Sync carried the mask");
    let step = s.undo.last().unwrap();
    assert!(step.edits_masks_in_place(a));
    assert!(!step.edits_masks_in_place(b));
}

/// PR #7005: a drag that deletes a mask and makes another under its id puts one in the place of the other, so its step
/// edits no masks in place; a drag that only adds a component to a mask still does.
#[test]
fn a_mask_made_anew_in_a_drag_is_no_edit_in_place() {
    let mut s = Session::with_demo();
    let a = s.active().unwrap();
    s.execute("mask.add", &json!({"kind": "colorRange"})).unwrap();
    let mask = s.active_mask;
    let drag = |s: &mut Session, edits: &[(&str, Value)]| {
        s.execute("develop.beginInteraction", &json!({"label": "Edit Mask"})).unwrap();
        for (id, params) in edits {
            s.execute(id, params).unwrap();
        }
        s.execute("develop.endInteraction", &json!({})).unwrap();
        s.undo.last().unwrap().edits_masks_in_place(a)
    };
    assert!(drag(&mut s, &[("mask.addComponent", json!({"kind": "colorRange", "op": "add"}))]), "one component added");
    assert!(!drag(&mut s, &[("mask.delete", json!({})), ("mask.add", json!({"kind": "colorRange"}))]));
    assert_eq!(s.active_mask, mask, "the new mask took the deleted one's id");
    // (a mask's sole component deleted takes the mask with it)
    s.execute("mask.addComponent", &json!({"kind": "colorRange", "op": "add"})).unwrap();
    let component = json!({"component": 0, "action": "delete"});
    let steps = s.undo.len();
    assert!(!drag(&mut s, &[("mask.component", component), ("mask.addComponent", json!({"kind": "radial", "op": "add"}))]));
    assert_eq!(s.undo.len(), steps + 1, "the drag made a step");
}

/// PR #7005: a redo over a drag's preview puts that preview aside, and its undo brings it back: what it holds is no
/// end of the step done again, so the undo edits no masks in place.
#[test]
fn a_redo_over_a_preview_is_no_edit_in_place() {
    let mut s = Session::with_demo();
    let a = s.active().unwrap();
    s.execute("mask.add", &json!({"kind": "colorRange"})).unwrap();
    s.execute("mask.sampleColor", &json!({"x": 0.05, "y": 0.05})).unwrap();
    s.execute("mask.sampleColor", &json!({"x": 0.5, "y": 0.5, "add": true})).unwrap();
    assert!(s.undo.last().unwrap().edits_masks_in_place(a));
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.redo", &json!({})).unwrap();
    assert!(s.undo.last().unwrap().edits_masks_in_place(a), "a redo over what the undo left");
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("develop.beginInteraction", &json!({"label": "Edit Mask"})).unwrap();
    s.execute("mask.delete", &json!({})).unwrap();
    s.execute("mask.add", &json!({"kind": "colorRange"})).unwrap();
    s.execute("edit.redo", &json!({})).unwrap();
    s.execute("develop.endInteraction", &json!({})).unwrap();
    assert!(!s.undo.last().unwrap().edits_masks_in_place(a), "the undo would bring the preview back");
}

/// PR #7005: a drag that turns a Color Range into another shape and back into a Color Range replaces the range, even
/// though the end has as many components as the start and only one differs: its step edits no masks in place. A drag
/// that changes the range's own samples still does.
#[test]
fn a_color_range_turned_into_another_shape_and_back_is_no_edit_in_place() {
    let mut s = Session::with_demo();
    let a = s.active().unwrap();
    s.execute("mask.add", &json!({"kind": "colorRange"})).unwrap();
    s.execute("mask.sampleColor", &json!({"x": 0.05, "y": 0.05})).unwrap();
    let range = |samples: Value| json!({"component": 0, "shape": {"kind": "colorRange", "samples": samples, "refine": 50.0}});
    let linear = json!({"component": 0, "shape": {"kind": "linear", "start": {"x": 0.1, "y": 0.1}, "end": {"x": 0.9, "y": 0.9}}});
    let drag = |s: &mut Session, edits: &[Value]| {
        s.execute("develop.beginInteraction", &json!({"label": "Drag"})).unwrap();
        for params in edits {
            s.execute("mask.update", params).unwrap();
        }
        s.execute("develop.endInteraction", &json!({})).unwrap();
        s.undo.last().unwrap().edits_masks_in_place(a)
    };
    assert!(drag(&mut s, &[range(json!([[0.4, 0.1, 0.1]]))]), "a range's samples changed");
    assert!(!drag(&mut s, &[linear, range(json!([[0.7, -0.1, 0.05]]))]), "a range made again in its place");
}

/// PR #7005: a redo during a drag that leaves every mask as it was (an Exposure drag) keeps the mark of a mask step.
#[test]
fn a_redo_over_a_preview_that_touches_no_mask_keeps_the_mark() {
    let mut s = Session::with_demo();
    let a = s.active().unwrap();
    s.execute("mask.add", &json!({"kind": "colorRange"})).unwrap();
    s.execute("mask.sampleColor", &json!({"x": 0.05, "y": 0.05})).unwrap();
    s.execute("mask.sampleColor", &json!({"x": 0.5, "y": 0.5, "add": true})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("develop.beginInteraction", &json!({"label": "Exposure"})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    s.execute("edit.redo", &json!({})).unwrap();
    // (the drag's preview is no step yet: the last one is the sample done again)
    assert!(s.undo.last().unwrap().edits_masks_in_place(a), "the redone sample edits its range in place");
    s.execute("develop.endInteraction", &json!({})).unwrap();
}

/// PR #7005: deleting or duplicating a component moves the ones after it; those are compared with themselves, so a
/// drag that deletes the shape before a Color Range, or duplicates it, makes one change and edits the range in place.
#[test]
fn a_component_deleted_or_duplicated_before_a_color_range_is_an_edit_in_place() {
    let mut s = Session::with_demo();
    let a = s.active().unwrap();
    let in_drag = |s: &mut Session, edits: &[(&str, Value)]| {
        s.execute("develop.beginInteraction", &json!({"label": "Edit Mask"})).unwrap();
        for (id, params) in edits {
            s.execute(id, params).unwrap();
        }
        s.execute("develop.endInteraction", &json!({})).unwrap();
        s.undo.last().unwrap().edits_masks_in_place(a)
    };
    s.execute("mask.add", &json!({"kind": "linear"})).unwrap();
    s.execute("mask.addComponent", &json!({"kind": "colorRange", "op": "add"})).unwrap();
    let duplicate = json!({"component": 0, "action": "duplicate"});
    assert!(in_drag(&mut s, &[("mask.component", duplicate)]), "the shape before the range duplicated");
    let delete = json!({"component": 0, "action": "delete"});
    let samples = json!({"component": 1, "shape": {"kind": "colorRange", "samples": [[0.4, 0.1, 0.1]], "refine": 50.0}});
    assert!(in_drag(&mut s, &[("mask.component", delete.clone()), ("mask.update", samples)]), "one shape deleted, then the range edited");
    assert!(in_drag(&mut s, &[("mask.component", delete)]), "the shape before the range deleted");
    let kinds: Vec<bool> =
        s.develop_of(a).unwrap().masks[0].components.iter().map(|c| matches!(c.shape, lightcraft_develop::MaskShape::ColorRange { .. })).collect();
    assert_eq!(kinds, [true], "the range is left");
}

/// PR #7005: a drag whose previews changed the masks and then put back masks just like its start's can hold another range
/// from then on, so a redo in it loses the in-place mark, whatever changed them: the range turned into another shape,
/// deleted and made again, or swapped for another range by a merge. A drag of other settings keeps it.
#[test]
fn a_redo_after_a_range_was_replaced_in_the_drag_loses_the_mark() {
    // a committed change of the range's samples, taken back: its redo carries the mark
    let redo_after = |edits: &[(&str, Value)]| {
        let mut s = Session::with_demo();
        let a = s.active().unwrap();
        s.execute("mask.add", &json!({"kind": "linear"})).unwrap();
        s.execute("mask.addComponent", &json!({"kind": "colorRange", "op": "add"})).unwrap();
        s.execute("mask.sampleColor", &json!({"component": 1, "x": 0.05, "y": 0.05})).unwrap();
        s.execute("mask.sampleColor", &json!({"component": 1, "x": 0.5, "y": 0.5, "add": true})).unwrap();
        s.execute("edit.undo", &json!({})).unwrap();
        let base = s.develop_of(a).unwrap().masks.clone();
        s.execute("develop.beginInteraction", &json!({"label": "Edit Mask"})).unwrap();
        // (`null`: the range as the drag found it; a merge of `null`: all the masks as the drag found them, of "other":
        // them with another range in its place)
        let mut other = base.clone();
        other[0].components[1].shape = lightcraft_develop::MaskShape::ColorRange { samples: vec![[0.3, 0.6, 0.1]], refine: 50.0 };
        for (id, params) in edits {
            let params = match (*id, params) {
                ("develop.merge", Value::Null) => json!({"settings": {"masks": base}}),
                ("develop.merge", _) => json!({"settings": {"masks": other}}),
                (_, Value::Null) => json!({"component": 1, "shape": base[0].components[1].shape}),
                _ => params.clone(),
            };
            s.execute(id, &params).unwrap();
        }
        assert_eq!(s.develop_of(a).unwrap().masks, base, "the masks look like the drag's start");
        s.execute("edit.redo", &json!({})).unwrap();
        let kept = s.undo.last().unwrap().edits_masks_in_place(a);
        s.execute("develop.endInteraction", &json!({})).unwrap();
        kept
    };
    let linear = json!({"component": 1, "shape": {"kind": "linear", "start": {"x": 0.1, "y": 0.1}, "end": {"x": 0.9, "y": 0.9}}});
    let delete = json!({"component": 1, "action": "delete"});
    let add = json!({"kind": "colorRange", "op": "add"});
    assert!(redo_after(&[("develop.set", json!({"control": "light.exposure", "value": 1.0}))]), "an Exposure preview keeps it");
    assert!(!redo_after(&[("mask.update", linear), ("mask.update", Value::Null)]), "turned into another shape and back");
    assert!(!redo_after(&[("mask.component", delete), ("mask.addComponent", add), ("mask.update", Value::Null)]), "deleted and made again");
    // another range under the same id and index, of the same kind, as many as there were: only who changed it tells
    assert!(!redo_after(&[("develop.merge", json!("other")), ("develop.merge", Value::Null)]), "swapped for another range by a merge and back");
}

#[test]
fn an_edit_committed_in_the_drag_ends_what_a_replaced_range_says() {
    // three committed sample changes of a range, `undone` of them taken back; a drag turns the range into a Linear and
    // back to its exact shape, then `between` runs; then `redos` redos follow in the drag. Returns the mark of each
    // redo, and that of the last redo's step once the drag has ended and an Undo has taken it back.
    let run = |undone: usize, between: &dyn Fn(&mut Session), redos: usize| {
        let mut s = Session::with_demo();
        let a = s.active().unwrap();
        s.execute("mask.add", &json!({"kind": "linear"})).unwrap();
        s.execute("mask.addComponent", &json!({"kind": "colorRange", "op": "add"})).unwrap();
        s.execute("mask.sampleColor", &json!({"component": 1, "x": 0.05, "y": 0.05})).unwrap();
        s.execute("mask.sampleColor", &json!({"component": 1, "x": 0.5, "y": 0.5, "add": true})).unwrap();
        s.execute("mask.sampleColor", &json!({"component": 1, "x": 0.9, "y": 0.9, "add": true})).unwrap();
        for _ in 0..undone {
            s.execute("edit.undo", &json!({})).unwrap();
        }
        let base = s.develop_of(a).unwrap().masks.clone();
        let linear = json!({"component": 1, "shape": {"kind": "linear", "start": {"x": 0.1, "y": 0.1}, "end": {"x": 0.9, "y": 0.9}}});
        s.execute("develop.beginInteraction", &json!({"label": "Edit Mask"})).unwrap();
        s.execute("mask.update", &linear).unwrap();
        s.execute("mask.update", &json!({"component": 1, "shape": base[0].components[1].shape})).unwrap();
        assert_eq!(s.develop_of(a).unwrap().masks, base, "the masks look like the drag's start");
        between(&mut s);
        let mut marks = Vec::new();
        for _ in 0..redos {
            s.execute("edit.redo", &json!({})).unwrap();
            marks.push(s.undo.last().unwrap().edits_masks_in_place(a));
        }
        s.execute("develop.endInteraction", &json!({})).unwrap();
        assert!(s.undo.last().unwrap().label != "Edit Mask", "the drag left no step of its own");
        s.execute("edit.undo", &json!({})).unwrap();
        marks.push(s.redo.last().unwrap().edits_masks_in_place(a));
        marks
    };
    // the first redo puts aside a preview that remade the range; the second redoes over what the first committed
    assert_eq!(run(2, &|_| {}, 2), [false, true, true], "a second Redo in the drag, and the Undo of it after");
    // LightCraft's own bookkeeping (an op applied without an undo step) moves the base onto the remade range, but is no
    // step of the history: what the masks hold is still the drag's, so the Redo after it, and the Undo of that, lose it
    let committed = |s: &mut Session| {
        let a = s.active().unwrap();
        let mut d = (*s.develop_of(a).unwrap()).clone();
        d.light.exposure += 0.5;
        let edited = s.catalog.photo(a).and_then(|p| p.edited.clone());
        s.apply_system(lightcraft_catalog::Op::SetDevelop { id: a, settings: std::sync::Arc::new(d), label: "Decode".into(), edited }).unwrap();
    };
    assert_eq!(run(1, &committed, 1), [false, false], "a Redo after bookkeeping in the drag, and the Undo of it after");
}

/// PR #7005: a Redo in a drag whose previews replaced a mask brings that preview back with its Undo, so the older steps
/// no longer go back to the masks it holds: they lose their mark. A drag of other settings leaves them.
#[test]
fn a_redo_over_a_replaced_mask_in_a_drag_ends_the_marks_of_older_steps() {
    let older_marked = |replace: bool| {
        let mut s = Session::with_demo();
        let a = s.active().unwrap();
        s.execute("mask.add", &json!({"kind": "colorRange"})).unwrap();
        s.execute("mask.sampleColor", &json!({"x": 0.05, "y": 0.05})).unwrap();
        s.execute("mask.sampleColor", &json!({"x": 0.5, "y": 0.5, "add": true})).unwrap();
        s.execute("edit.undo", &json!({})).unwrap();
        s.execute("develop.beginInteraction", &json!({"label": "Edit Mask"})).unwrap();
        if replace {
            s.execute("mask.delete", &json!({})).unwrap();
            s.execute("mask.add", &json!({"kind": "colorRange"})).unwrap();
        } else {
            s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
        }
        s.execute("edit.redo", &json!({})).unwrap();
        let older = s.undo[s.undo.len() - 2].edits_masks_in_place(a);
        s.execute("develop.endInteraction", &json!({})).unwrap();
        older
    };
    assert!(older_marked(false), "an Exposure drag");
    assert!(!older_marked(true), "a mask made anew in the drag");
}

/// PR #7005: an effect applied to the other selected photos commits in a drag, and takes the masks the drag's previews
/// replaced as what its Undo brings back: the older steps lose their mark.
#[test]
fn an_effect_on_selected_photos_over_a_replaced_mask_ends_the_marks_of_older_steps() {
    let mut s = Session::with_demo();
    with_effect(&mut s, "Bright", json!({"exposure": 1}));
    let ids: Vec<u64> = s.catalog.photos().take(2).map(|p| p.id.0).collect();
    let (a, b) = (lightcraft_catalog::PhotoId(ids[0]), lightcraft_catalog::PhotoId(ids[1]));
    s.execute("library.select", &json!({"ids": ids, "active": ids[1]})).unwrap();
    s.execute("mask.add", &json!({"kind": "radial", "name": "Face"})).unwrap();
    s.execute("library.select", &json!({"ids": ids, "active": ids[0]})).unwrap();
    s.execute("mask.add", &json!({"kind": "colorRange", "name": "Face"})).unwrap();
    assert!(s.undo.last().unwrap().edits_masks_in_place(a));
    s.execute("develop.beginInteraction", &json!({"label": "Edit Mask"})).unwrap();
    s.execute("mask.delete", &json!({})).unwrap();
    s.execute("mask.add", &json!({"kind": "colorRange", "name": "Face"})).unwrap();
    s.execute("mask.applyEffect", &json!({"name": "Bright", "photos": "selected", "remember": false})).unwrap();
    let (step, older) = s.undo.split_last().unwrap();
    assert!(step.edits_masks_in_place(a), "the effect edits the masks of its photo in place");
    assert!(older.iter().all(|e| !e.edits_masks_in_place(a)), "the steps below go back to other masks than the ones shown");
    assert!(older.iter().any(|e| e.edits_masks_in_place(b)), "other photos' steps are left");
    s.execute("develop.endInteraction", &json!({})).unwrap();
}

/// PR #7005: two mask steps folded into one can be a mask deleted and another made under its id: no mark. One does.
#[test]
fn two_mask_steps_folded_into_one_edit_no_masks_in_place() {
    let mut s = Session::with_demo();
    let a = s.active().unwrap();
    s.execute("mask.add", &json!({"kind": "colorRange"})).unwrap();
    s.execute("mask.sampleColor", &json!({"x": 0.05, "y": 0.05})).unwrap();
    assert!(s.undo.last().unwrap().edits_masks_in_place(a));
    s.merge_undo(2, "Folded");
    assert!(!s.undo.last().unwrap().edits_masks_in_place(a));
}

/// PR #7005: the mark of the photo whose masks an edit changes in place is put back when the edit panics, so the next
/// step is not marked.
#[test]
fn a_panic_in_a_mask_edit_leaves_no_mark_for_the_next_step() {
    let mut s = Session::with_demo();
    let a = s.active().unwrap();
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = s.editing_masks_of(a, |_| -> crate::Result<()> { panic!("an edit that panics") });
    }));
    assert!(panicked.is_err());
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    assert!(!s.undo.last().unwrap().edits_masks_in_place(a));
}
