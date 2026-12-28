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

/// A channel's mean level (0..1) from its cell counts, rows running from 100 % at the top.
fn mean_level(r: &serde_json::Value, channel: &str) -> f64 {
    let levels = r["levels"].as_u64().unwrap() as usize;
    let columns = r["columns"].as_u64().unwrap() as usize;
    let counts: Vec<f64> = r[channel]["counts"].as_array().unwrap().iter().map(|c| c.as_f64().unwrap()).collect();
    let total: f64 = counts.iter().sum();
    assert!(total > 0.0, "{channel}");
    let weighted: f64 = counts.iter().enumerate().map(|(i, n)| n * (levels - 1 - i / columns) as f64 / (levels - 1) as f64).sum();
    weighted / total
}

/// Warming the photo lifts red against blue on the channel grids.
#[test]
fn warming_the_photo_raises_red_over_blue() {
    let mut s = demo();
    let gap = |r: &serde_json::Value| mean_level(r, "red") - mean_level(r, "blue");
    let before = s.execute("photo.waveform", &json!({"size": 128, "cells": true})).unwrap();
    s.execute("develop.set", &json!({"control": "wb.temp", "value": 9000.0})).unwrap();
    let after = s.execute("photo.waveform", &json!({"size": 128, "cells": true})).unwrap();
    assert!(gap(&after) > gap(&before), "{} vs {}", gap(&after), gap(&before));
}

/// With cells asked for, every channel's counts hold each counted pixel once.
#[test]
fn each_channel_counts_every_pixel() {
    let mut s = demo();
    let r = s.execute("photo.waveform", &json!({"size": 64, "cells": true})).unwrap();
    let total = r["total"].as_u64().unwrap();
    let cells = (r["columns"].as_u64().unwrap() * r["levels"].as_u64().unwrap()) as usize;
    for channel in ["red", "green", "blue"] {
        let counts = r[channel]["counts"].as_array().unwrap();
        assert_eq!(counts.len(), cells, "{channel}");
        assert_eq!(counts.iter().filter_map(|c| c.as_u64()).sum::<u64>(), total, "{channel}");
    }
    let summary = s.execute("photo.waveform", &json!({"size": 64})).unwrap();
    assert!(summary["red"].get("counts").is_none());
}
