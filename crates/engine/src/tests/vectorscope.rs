//! `photo.vectorscope`: the Vectorscope's numbers without the GUI.

use serde_json::json;

use super::demo;

/// Taking the colour out of a photo pulls its scope into the centre: every pixel lands in the grey
/// cells, so the busiest cell holds (nearly) all of them, and the colour under a point has no hue.
#[test]
fn a_desaturated_photo_collapses_to_the_center() {
    let mut s = demo();
    let colorful = s.execute("photo.vectorscope", &json!({"size": 128, "at": [0.5, 0.5]})).unwrap();
    let total = colorful["total"].as_u64().unwrap();
    assert!(total > 0, "{colorful}");
    let spread = colorful["peak"].as_u64().unwrap();
    assert!(colorful["at"]["rgb"].is_array(), "{colorful}");
    s.execute("develop.set", &json!({"control": "color.saturation", "value": -100})).unwrap();
    let gray = s.execute("photo.vectorscope", &json!({"size": 128, "at": [0.5, 0.5], "cells": true})).unwrap();
    let peak = gray["peak"].as_u64().unwrap();
    assert!(peak > spread, "the gray photo's busiest cell holds more: {peak} vs {spread}");
    assert_eq!(gray["skinShare"], json!(0.0));
    let (cb, cr) = (gray["at"]["cb"].as_f64().unwrap(), gray["at"]["cr"].as_f64().unwrap());
    assert!(cb.hypot(cr) < 0.02, "a gray pixel has no chroma: {cb} {cr}");
    assert!(gray["at"]["hueDegrees"].is_null(), "and no hue");
    // (nearly) every pixel is in the cells round the centre
    let n = gray["gridSize"].as_u64().unwrap() as usize;
    let counts: Vec<u64> = gray["counts"].as_array().unwrap().iter().filter_map(|c| c.as_u64()).collect();
    let mid = n / 2;
    let central: u64 = (mid - 2..=mid + 1).flat_map(|r| (mid - 2..=mid + 1).map(move |c| r * n + c)).map(|i| counts[i]).sum();
    assert!(central as f64 >= 0.99 * total as f64, "{central} of {total} in the centre");
}

/// The grid comes only when asked for, and malformed parameters are refused rather than read as
/// something else.
#[test]
fn the_grid_is_opt_in_and_bad_parameters_are_refused() {
    let mut s = demo();
    let summary = s.execute("photo.vectorscope", &json!({"size": 64})).unwrap();
    assert!(summary.get("counts").is_none());
    assert!(s.execute("photo.vectorscope", &json!({"size": 64.0})).is_ok(), "a whole number written with a point");
    let full = s.execute("photo.vectorscope", &json!({"size": 64, "cells": true})).unwrap();
    let n = full["gridSize"].as_u64().unwrap() as usize;
    let counts = full["counts"].as_array().unwrap();
    assert_eq!(counts.len(), n * n);
    assert_eq!(counts.iter().filter_map(|c| c.as_u64()).sum::<u64>(), full["total"].as_u64().unwrap());
    for bad in [
        json!({"size": 8}),
        json!({"size": "big"}),
        json!({"at": [2.0, 0.5]}),
        json!({"at": [0.5]}),
        json!({"at": [0.2, "x", 0.7]}),
        json!({"cells": "true"}),
        json!({"size": 64.5}),
        json!([]),
        json!({"id": 9999}),
    ] {
        assert!(s.execute("photo.vectorscope", &bad).is_err(), "{bad}");
    }
}

/// A read keeps the file it decoded for the next render, as a render for the screen does.
#[test]
fn the_decoded_photo_is_kept_for_the_next_render() {
    use crate::media::SourceLevel;
    let mut s = demo();
    let id = s.active().expect("a photo");
    s.media.clear_sources();
    let kept = |s: &crate::Session| [SourceLevel::Thumb, SourceLevel::Preview, SourceLevel::Full].into_iter().any(|l| s.media.has_source(id, l));
    assert!(!kept(&s));
    s.execute("photo.vectorscope", &json!({"size": 128})).unwrap();
    assert!(kept(&s), "the decoded source is cached");
}
