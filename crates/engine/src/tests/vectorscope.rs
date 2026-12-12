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

/// The scopes say which space they measured in, plot the same photo differently in another, and
/// refuses a space it can't measure.
#[test]
fn a_scope_space_is_echoed_changes_the_plot_and_a_bad_one_is_refused() {
    let mut s = demo();
    let srgb = s.execute("photo.vectorscope", &json!({"size": 128})).unwrap();
    let p3 = s.execute("photo.vectorscope", &json!({"size": 128, "space": "displayP3"})).unwrap();
    assert_eq!(srgb["space"], json!("srgb"));
    assert_eq!(p3["space"], json!("displayP3"));
    assert!(p3["total"].as_u64().unwrap() > 0, "{p3}");
    let w = s.execute("photo.waveform", &json!({"size": 64, "space": "rec2020"})).unwrap();
    assert_eq!(w["space"], json!("rec2020"));
    // the same photo's pixels are the same colours, so the cells held in each space differ
    let mut cells = |space: &str| s.execute("photo.vectorscope", &json!({"size": 128, "space": space, "cells": true})).unwrap()["counts"].clone();
    assert_ne!(cells("srgb"), cells("rec2020"));
    for bad in [json!({"space": "prophoto"}), json!({"space": 3}), json!({"space": "nonsense"})] {
        assert!(s.execute("photo.vectorscope", &bad).is_err(), "{bad}");
        assert!(s.execute("photo.waveform", &bad).is_err(), "{bad}");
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
