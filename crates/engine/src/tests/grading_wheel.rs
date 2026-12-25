//! Color Grading wheel commands: `grading.copyWheel`, `grading.pasteWheel`, `grading.resetWheel`.

use lightcraft_develop::{ColorGrading, Wheel};
use serde_json::json;

use crate::Session;

fn grading(s: &Session) -> ColorGrading {
    s.develop_of(s.active().unwrap()).unwrap().grading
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
    s.execute("grading.copyWheel", &json!({"wheel": "shadows"})).unwrap();
    let undo = s.undo.len();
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
fn reset_all_clears_the_four_wheels_and_keeps_blending_and_balance() {
    let mut s = tinted();
    let before = grading(&s);
    let undo = s.undo.len();
    s.execute("grading.resetWheel", &json!({})).unwrap();
    let w = Wheel::default();
    assert_eq!(grading(&s), ColorGrading { shadows: w, midtones: w, highlights: w, global: w, ..before });
    assert_eq!(s.undo.len(), undo + 1);
    // already neutral: nothing to record
    s.execute("grading.resetWheel", &json!({"wheel": "midtones"})).unwrap();
    s.execute("grading.resetWheel", &json!({"wheel": "all"})).unwrap();
    assert_eq!(s.undo.len(), undo + 1);
}

#[test]
fn nothing_copied_and_bad_wheel_names_are_errors() {
    let mut s = tinted();
    let before = grading(&s);
    assert!(s.execute("grading.pasteWheel", &json!({"wheel": "shadows"})).is_err(), "nothing copied yet");
    for command in ["grading.copyWheel", "grading.pasteWheel"] {
        assert!(s.execute(command, &json!({})).is_err(), "{command}");
        assert!(s.execute(command, &json!({"wheel": "all"})).is_err(), "{command}");
    }
    for wheel in [json!("sideways"), json!(3)] {
        assert!(s.execute("grading.resetWheel", &json!({"wheel": wheel})).is_err(), "{wheel}");
    }
    assert_eq!(grading(&s), before);
}
