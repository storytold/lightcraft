//! `photo.waveform`: the Waveform's numbers without the GUI.

use serde_json::json;

use super::demo;

/// The mean of the brightest luma of each column that has pixels.
fn mean_high(r: &serde_json::Value) -> f64 {
    let highs: Vec<f64> = r["high"].as_array().unwrap().iter().filter_map(|v| v.as_f64()).collect();
    assert!(!highs.is_empty(), "{r}");
    highs.iter().sum::<f64>() / highs.len() as f64
}

/// Darkening the photo moves its waveform down: the brightest luma of its columns drops, and the
/// colour under a point is darker.
#[test]
fn a_darker_photo_sits_lower_on_the_waveform() {
    let mut s = demo();
    let before = s.execute("photo.waveform", &json!({"size": 128, "at": [0.5, 0.5]})).unwrap();
    assert!(before["total"].as_u64().unwrap() > 0, "{before}");
    assert!(before["columns"].as_u64().unwrap() > 0 && before["levels"].as_u64().unwrap() > 0);
    s.execute("develop.set", &json!({"control": "light.exposure", "value": -3.0})).unwrap();
    let after = s.execute("photo.waveform", &json!({"size": 128, "at": [0.5, 0.5]})).unwrap();
    assert!(mean_high(&after) < mean_high(&before), "{} vs {}", mean_high(&after), mean_high(&before));
    assert!(after["at"]["luma"].as_f64().unwrap() < before["at"]["luma"].as_f64().unwrap(), "{after} vs {before}");
}

/// The counts come only when asked for, hold every counted pixel in `columns × levels` cells, and
/// malformed parameters are refused rather than read as something else.
#[test]
fn the_counts_are_opt_in_and_bad_parameters_are_refused() {
    let mut s = demo();
    let summary = s.execute("photo.waveform", &json!({"size": 64})).unwrap();
    assert!(summary.get("counts").is_none());
    assert!(s.execute("photo.waveform", &json!({"size": 64.0})).is_ok(), "a whole number written with a point");
    let full = s.execute("photo.waveform", &json!({"size": 64, "cells": true})).unwrap();
    let (columns, levels) = (full["columns"].as_u64().unwrap() as usize, full["levels"].as_u64().unwrap() as usize);
    let counts = full["counts"].as_array().unwrap();
    assert_eq!(counts.len(), columns * levels);
    assert_eq!(counts.iter().filter_map(|c| c.as_u64()).sum::<u64>(), full["total"].as_u64().unwrap());
    assert_eq!(full["low"].as_array().unwrap().len(), columns);
    assert_eq!(full["high"].as_array().unwrap().len(), columns);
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
        assert!(s.execute("photo.waveform", &bad).is_err(), "{bad}");
    }
}
