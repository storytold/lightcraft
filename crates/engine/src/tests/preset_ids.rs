//! Every preset has an id of its own (#4903): Create Preset never reuses one, and a library whose
//! preset file already holds two presets with one id keeps both when it is opened.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::Session;

/// A test's library folder, removed when the test ends, also when an assertion fails.
struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn temp_dir(tag: &str) -> Dir {
    let d = std::env::temp_dir().join(format!("lc-preset-ids-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    Dir(d)
}

/// Create a preset named `name` from the active photo with its exposure at `ev` → its id.
fn create(s: &mut Session, name: &str, ev: f64) -> String {
    s.execute("develop.set", &json!({"control": "light.exposure", "value": ev})).unwrap();
    let r = s.execute("preset.create", &json!({"name": name, "groups": ["light"]})).unwrap();
    r["id"].as_str().unwrap().to_string()
}

/// The user presets as (id, exposure), in list order.
fn user_presets(s: &Session) -> Vec<(String, f64)> {
    s.presets.iter().filter(|p| !p.builtin).map(|p| (p.id.clone(), p.settings["light"]["exposure"].as_f64().unwrap_or(f64::NAN))).collect()
}

fn reopen(s: Session, lib: &Path) -> Session {
    let mut s = s;
    s.close_library().unwrap();
    drop(s);
    let mut t = Session::new();
    t.open_library(lib, false).unwrap();
    t
}

/// The issue's steps: create X and Y, delete X, create Y again. The list's length is back where it
/// was, but the new preset still gets an id of its own, and both Ys survive reopening the library.
#[test]
fn a_preset_created_after_a_delete_gets_an_id_of_its_own() {
    let lib = temp_dir("create");
    let mut s = Session::new();
    s.open_library(&lib.0, true).unwrap();
    let x = create(&mut s, "X", 1.0);
    let y = create(&mut s, "Y", 2.0);
    s.execute("preset.delete", &json!({"id": x})).unwrap();
    let y2 = create(&mut s, "Y", -2.0);
    assert_ne!(y2, y, "a new preset never takes a live id");
    // each id names its own preset: deleting the new one leaves the first
    let ids: Vec<String> = user_presets(&s).into_iter().map(|(id, _)| id).collect();
    assert_eq!(ids, [y.clone(), y2.clone()]);
    s.persist().unwrap();
    let t = reopen(s, &lib.0);
    assert_eq!(user_presets(&t), [(y, 2.0), (y2, -2.0)], "both presets come back with their own settings");
}

/// A preset file written before the fix, with two user presets under one id: opening the library
/// keeps both, the first under its id and the second under a free one, which is not the id of a
/// later preset in the file. A user preset with a built-in preset's id is still left out.
#[test]
fn presets_that_share_an_id_in_the_file_are_both_kept() {
    let lib = temp_dir("load");
    let mut s = Session::new();
    s.open_library(&lib.0, true).unwrap();
    let a = create(&mut s, "Y", 2.0);
    create(&mut s, "Z", -2.0);
    create(&mut s, "W", 1.5);
    create(&mut s, "Builtin clash", 0.5);
    s.persist().unwrap();
    s.close_library().unwrap();
    drop(s);
    let file = lib.0.join("presets.json");
    let mut v: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let builtin = crate::presets::builtin().first().map(|p| p.id.clone()).unwrap();
    // the id a replacement for `a` would take first, already used by a later preset
    let later = format!("{a}-2");
    v["user"][1]["id"] = json!(a);
    v["user"][2]["id"] = json!(later);
    v["user"][3]["id"] = json!(builtin);
    std::fs::write(&file, serde_json::to_vec(&v).unwrap()).unwrap();

    let mut t = Session::new();
    t.open_library(&lib.0, false).unwrap();
    let got = user_presets(&t);
    assert_eq!(got.len(), 3, "{got:?}");
    assert_eq!(got[0], (a.clone(), 2.0), "the first keeps its id");
    assert!(got[1].0 != a && got[1].0 != later, "the second gets an id no other preset has: {got:?}");
    assert_eq!(got[1].1, -2.0, "and keeps its settings");
    assert_eq!(got[2], (later, 1.5), "a later preset keeps its own id");
    assert!(t.presets.iter().filter(|p| p.id == builtin).all(|p| p.builtin), "the built-in preset's id stays the built-in's");
}
