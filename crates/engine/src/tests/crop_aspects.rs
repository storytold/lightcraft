//! The crop tool's own aspect ratios (issue #1854): saved under a name, in any number, reordered,
//! deleted, built-in ones hidden, all app-wide (the app keeps them in its ui.json, not a library's prefs.json).

use std::path::PathBuf;

use serde_json::json;

use crate::Session;

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-crop-aspects-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// `crop.aspects` as (name, hidden) pairs, in menu order.
fn listed(s: &mut Session) -> Vec<(String, bool)> {
    let r = s.execute("crop.aspects", &json!({})).unwrap();
    r["aspects"].as_array().unwrap().iter().map(|a| (a["name"].as_str().unwrap().to_string(), a["hidden"] == true)).collect()
}

fn custom_names(s: &Session) -> Vec<String> {
    s.crop_aspects.custom.iter().map(|a| a.name.clone()).collect()
}

#[test]
fn the_list_starts_with_the_built_in_ratios() {
    let mut s = Session::with_demo();
    let names: Vec<String> = listed(&mut s).into_iter().map(|(n, _)| n).collect();
    assert_eq!(names.first().map(String::as_str), Some("Free"));
    assert_eq!(names.get(1).map(String::as_str), Some("Original"));
    assert_eq!(names.len(), 10, "{names:?}");
    let r = s.execute("crop.aspects", &json!({})).unwrap();
    let square = r["aspects"].as_array().unwrap().iter().find(|a| a["aspect"] == "1x1").unwrap();
    assert_eq!(square["builtin"], true);
}

#[test]
fn saving_adds_named_ratios_without_a_limit_and_replaces_one_by_name() {
    let mut s = Session::with_demo();
    for i in 1..=12 {
        s.execute("crop.customAspect.save", &json!({"name": format!("Format {i}"), "aspect": [i, 7]})).unwrap();
    }
    assert_eq!(s.crop_aspects.custom.len(), 12, "more than Lightroom's five");
    let r = s.execute("crop.customAspect.save", &json!({"name": "Instagram Portrait", "aspect": [4, 5]})).unwrap();
    assert!(r["aspects"].as_array().unwrap().iter().any(|a| a["name"] == "Instagram Portrait" && a["aspect"] == json!([4.0, 5.0])));
    // the same name (any case) replaces the ratio in place, keeping its position
    s.execute("crop.customAspect.save", &json!({"name": "format 3", "aspect": "1080x1350"})).unwrap();
    assert_eq!(s.crop_aspects.custom.len(), 13);
    assert_eq!(s.crop_aspects.custom[2].name, "format 3");
    assert_eq!(s.crop_aspects.custom[2].aspect, [1080.0, 1350.0]);
    // a saved ratio is listed after the built-ins
    let names: Vec<String> = listed(&mut s).into_iter().map(|(n, _)| n).collect();
    assert_eq!(names.get(10).map(String::as_str), Some("Format 1"));
    assert_eq!(names.last().map(String::as_str), Some("Instagram Portrait"));
}

#[test]
fn bad_ratios_and_names_are_refused_and_change_nothing() {
    let mut s = Session::with_demo();
    s.execute("crop.customAspect.save", &json!({"name": "Print", "aspect": [7, 5]})).unwrap();
    let before = s.crop_aspects.clone();
    for p in [
        json!({"name": "", "aspect": [3, 2]}),
        json!({"name": "   ", "aspect": [3, 2]}),
        json!({"aspect": [3, 2]}),
        json!({"name": "No ratio"}),
        json!({"name": "Zero", "aspect": [0, 2]}),
        json!({"name": "Negative", "aspect": [-3, 2]}),
        json!({"name": "Too wide", "aspect": [1000, 1]}),
        json!({"name": "One number", "aspect": [3]}),
        json!({"name": "Text", "aspect": "wide"}),
        json!({"name": "Free", "aspect": [3, 2]}),
        json!({"name": "original", "aspect": [3, 2]}),
        json!({"name": "x".repeat(200), "aspect": [3, 2]}),
    ] {
        assert!(s.execute("crop.customAspect.save", &p).is_err(), "refused: {p}");
    }
    assert_eq!(s.crop_aspects, before);
}

/// What `crop.customAspect.save` keeps, `crop.aspect` applies: a ratio whose numbers round to zero
/// hundredths (the precision `crop.aspect` stores) is refused when saved and dropped on load,
/// instead of becoming a menu entry that can't be used (#1856 review).
#[test]
fn a_saved_ratio_can_always_be_applied() {
    let mut s = Session::with_demo();
    for tiny in [[0.001, 0.001], [0.0049, 0.0049], [3.0, 0.004]] {
        let applied = s.execute("crop.aspect", &json!({"aspect": tiny}));
        assert!(applied.is_err(), "crop.aspect refuses {tiny:?}");
        assert!(!crate::cmd::crop_aspects::valid_ratio(tiny[0], tiny[1]), "{tiny:?}");
        assert!(s.execute("crop.customAspect.save", &json!({"name": "Tiny", "aspect": tiny})).is_err(), "saving {tiny:?}");
    }
    assert!(s.crop_aspects.custom.is_empty());
    for small in [[0.005, 0.005], [0.01, 0.01], [3.0, 2.0]] {
        s.execute("crop.customAspect.save", &json!({"name": "Small", "aspect": small})).unwrap();
        s.execute("crop.aspect", &json!({"aspect": small})).unwrap();
    }
    let loaded = crate::cmd::crop_aspects::CropAspects {
        custom: vec![
            crate::cmd::crop_aspects::CustomAspect { name: "Tiny".into(), aspect: [0.001, 0.001] },
            crate::cmd::crop_aspects::CustomAspect { name: "Small".into(), aspect: [0.005, 0.005] },
        ],
        hidden: Vec::new(),
    }
    .sanitized();
    assert_eq!(loaded.custom.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["Small"]);
}

#[test]
fn saved_ratios_move_and_delete() {
    let mut s = Session::with_demo();
    for (name, w, h) in [("A4", 210, 297), ("Print", 7, 5), ("Banner", 3, 1)] {
        s.execute("crop.customAspect.save", &json!({"name": name, "aspect": [w, h]})).unwrap();
    }
    s.execute("crop.customAspect.move", &json!({"name": "banner", "to": 0})).unwrap();
    assert_eq!(custom_names(&s), ["Banner", "A4", "Print"]);
    // past the end: last
    s.execute("crop.customAspect.move", &json!({"name": "Banner", "to": 99})).unwrap();
    assert_eq!(custom_names(&s), ["A4", "Print", "Banner"]);
    s.execute("crop.customAspect.move", &json!({"name": "Print", "to": 0})).unwrap();
    assert_eq!(custom_names(&s), ["Print", "A4", "Banner"]);
    assert!(s.execute("crop.customAspect.move", &json!({"name": "Nope", "to": 0})).is_err());
    assert!(s.execute("crop.customAspect.move", &json!({"name": "A4"})).is_err(), "needs `to`");
    s.execute("crop.customAspect.delete", &json!({"name": "a4"})).unwrap();
    assert_eq!(custom_names(&s), ["Print", "Banner"]);
    assert!(s.execute("crop.customAspect.delete", &json!({"name": "A4"})).is_err(), "already gone");
    assert!(s.execute("crop.customAspect.delete", &json!({"name": "Original"})).is_err(), "built-ins can't be deleted");
}

#[test]
fn built_in_ratios_hide_and_show_but_free_and_original_stay() {
    let mut s = Session::with_demo();
    s.execute("crop.builtinAspect.hide", &json!({"aspect": "8.5x11"})).unwrap();
    s.execute("crop.builtinAspect.hide", &json!({"aspect": "16x10", "hidden": true})).unwrap();
    s.execute("crop.builtinAspect.hide", &json!({"aspect": "16x10"})).unwrap();
    assert_eq!(s.crop_aspects.hidden, ["8.5x11", "16x10"], "hiding twice is one entry");
    let hidden: Vec<String> = listed(&mut s).into_iter().filter(|(_, h)| *h).map(|(n, _)| n).collect();
    assert_eq!(hidden, ["8.5 × 11", "16 × 10"]);
    s.execute("crop.builtinAspect.hide", &json!({"aspect": "8.5x11", "hidden": false})).unwrap();
    assert_eq!(s.crop_aspects.hidden, ["16x10"]);
    for key in ["free", "original", "7x5", "nonsense"] {
        assert!(s.execute("crop.builtinAspect.hide", &json!({"aspect": key})).is_err(), "{key}");
    }
    // a hidden ratio still applies by its value (only the menu leaves it out); a preset takes the
    // crop's orientation (#2253), so 16 × 10 may come out portrait
    s.execute("crop.aspect", &json!({"aspect": "16x10"})).unwrap();
    let id = s.active().unwrap();
    let (w, h) = s.develop_of(id).unwrap().crop.aspect.unwrap();
    assert_eq!((w.max(h), w.min(h)), (1600, 1000));
}

/// Issue #1854: the saved and hidden ratios are app-wide, not a library's. Opening another library leaves them as
/// they are, and no library's prefs.json holds them (the app keeps them in its ui.json).
#[test]
fn saved_and_hidden_ratios_are_the_same_in_every_library() {
    let (lib_a, lib_b) = (temp_dir("app-wide-a"), temp_dir("app-wide-b"));
    let mut s = Session::new().with_fs();
    s.open_library(&lib_a, true).unwrap();
    s.execute("crop.customAspect.save", &json!({"name": "Instagram Portrait", "aspect": [4, 5]})).unwrap();
    s.execute("crop.customAspect.save", &json!({"name": "Cinema", "aspect": [2.39, 1]})).unwrap();
    s.execute("crop.customAspect.move", &json!({"name": "Cinema", "to": 0})).unwrap();
    s.execute("crop.builtinAspect.hide", &json!({"aspect": "5x7"})).unwrap();
    s.close_library().unwrap();
    s.open_library(&lib_b, true).unwrap();
    assert_eq!(custom_names(&s), ["Cinema", "Instagram Portrait"], "the same list in another library");
    assert_eq!(s.crop_aspects.custom[0].aspect, [2.39, 1.0]);
    assert_eq!(s.crop_aspects.hidden, ["5x7"]);
    s.close_library().unwrap();
    let prefs = std::fs::read_to_string(lib_a.join("prefs.json")).unwrap_or_default();
    assert!(!prefs.contains("Cinema"), "not in the library's prefs.json");
    let _ = std::fs::remove_dir_all(&lib_a);
    let _ = std::fs::remove_dir_all(&lib_b);
}

/// A hand-edited list (in the app's ui.json) can't put a ratio in the menu that `crop.aspect` would refuse, an empty or
/// duplicate name, or hide Free / Original: those entries are dropped when it is read.
#[test]
fn a_hand_edited_list_keeps_only_valid_ratios() {
    let read: crate::cmd::crop_aspects::CropAspects = serde_json::from_value(json!({
        "custom": [
            {"name": "Keep", "aspect": [3, 2]},
            {"name": "keep", "aspect": [5, 4]},
            {"name": "", "aspect": [5, 4]},
            {"name": "Flat", "aspect": [0, 4]},
            {"name": "Wild", "aspect": [1e9, 1]},
            {"name": "Free", "aspect": [1, 1]},
            {"name": "Fine", "aspect": [5, 4]}
        ],
        "hidden": ["free", "original", "4x3", "4x3", "bogus"]
    }))
    .unwrap();
    let read = read.sanitized();
    let names: Vec<&str> = read.custom.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["Keep", "Fine"]);
    assert_eq!(read.hidden, ["4x3"]);
}

/// CodeRabbit on #3762: a ratio that is over 20:1 once rounded to hundredths is refused (what
/// `crop.aspect` stores is the rounded pair), and `hidden` must be a boolean when it is given.
#[test]
fn rounded_ratios_and_hidden_flags_are_checked() {
    let mut s = Session::with_demo();
    // 0.0149 : 0.297 is 1 : 19.9, inside the limit, but it is stored as (1, 30): 1 : 30
    let rounds_too_thin = [0.0149, 0.297];
    assert!(rounds_too_thin[1] / rounds_too_thin[0] < lightcraft_geom::MAX_RATIO, "within the limit as given");
    assert!(s.execute("crop.aspect", &json!({"aspect": rounds_too_thin})).is_err(), "1:30 once rounded");
    assert!(s.execute("crop.customAspect.save", &json!({"name": "Thin", "aspect": rounds_too_thin})).is_err());
    assert!(!crate::cmd::crop_aspects::valid_ratio(rounds_too_thin[0], rounds_too_thin[1]));
    s.execute("crop.aspect", &json!({"aspect": [1, 0.05]})).unwrap();
    for bad in [json!("yes"), json!(1), json!([true])] {
        let e = s.execute("crop.builtinAspect.hide", &json!({"aspect": "4x5", "hidden": bad})).unwrap_err().to_string();
        assert!(e.contains("true or false"), "{bad}: {e}");
    }
    assert!(s.crop_aspects.hidden.is_empty());
    s.execute("crop.builtinAspect.hide", &json!({"aspect": "4x5", "hidden": null})).unwrap();
    assert_eq!(s.crop_aspects.hidden, ["4x5"]);
}

/// CodeRabbit on #3148: a lock is remembered as its pair in numbers. 1:20 on a photo of that shape is stored as
/// (1, 20), and 0.01 / 0.2 is a little less than 1/20 as a float: it must still be taken back.
#[test]
fn a_lock_on_the_20_to_1_limit_can_be_given_back_in_numbers() {
    let mut s = Session::with_demo();
    for n in 1..=200_u32 {
        let (short, long) = (f64::from(n) / 100.0, f64::from(20 * n) / 100.0);
        for pair in [[short, long], [long, short]] {
            s.execute("crop.aspect", &json!({"aspect": pair})).unwrap_or_else(|e| panic!("{pair:?}: {e}"));
        }
        let over = [short, f64::from(20 * n + 1) / 100.0];
        assert!(s.execute("crop.aspect", &json!({"aspect": over})).is_err(), "{over:?} is over the limit");
    }
}

/// A saved ratio that doesn't read (a hand-edited ui.json) is left out; the other ratios, and
/// the rest of the settings, still load.
#[test]
fn a_saved_ratio_that_doesnt_read_is_skipped_not_the_whole_file() {
    let read: crate::cmd::crop_aspects::CropAspects = serde_json::from_value(json!({
        "custom": [{"name": "Pano", "aspect": [3, 1]}, {"name": "Broken", "aspect": "3x1"}, {"name": "Story", "aspect": [9, 16]}],
        "hidden": ["4x5", 7],
    }))
    .unwrap();
    let names: Vec<&str> = read.custom.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["Pano", "Story"]);
    assert_eq!(read.hidden, ["4x5"]);
    let not_lists: crate::cmd::crop_aspects::CropAspects = serde_json::from_value(json!({"custom": 3, "hidden": "4x5"})).unwrap();
    assert_eq!(not_lists, Default::default());
}
