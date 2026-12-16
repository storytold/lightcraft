//! The toast at the end of an import that converted negatives without measuring them: the reason for one photo, the
//! count for several, and nothing for scans that were measured.

use std::time::Duration;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const SETTLE: Duration = Duration::from_secs(120);
const IMPORT_TIMEOUT: Duration = Duration::from_secs(60);

fn write_png(path: &std::path::Path, pixel: impl Fn(usize, usize) -> [u8; 3]) {
    let (w, h) = (48usize, 32usize);
    let data: Vec<[u8; 4]> = (0..w * h).map(|i| pixel(i % w, i / w)).map(|[r, g, b]| [r, g, b, 255]).collect();
    let img = lightcraft_raster::Rgba8 { width: w, height: h, data };
    let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// Import the files `make` writes into a folder, with a default preset that converts negatives, and return the toast
/// the import ends with.
fn import(tag: &str, make: impl Fn(&std::path::Path)) -> String {
    let dir = std::env::temp_dir().join(format!("lc-ui-import-not-measured-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    make(&dir);
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.presets.push(lightcraft_develop::Preset {
        id: "user.1.convert".into(),
        name: "Convert".into(),
        group: "User Presets".into(),
        settings: serde_json::json!({"negative": {"enabled": true}}),
        favorite: false,
        builtin: false,
    });
    session.import_defaults.other_preset = Some("user.1.convert".into());
    let mut h = Headless::new(LightcraftApp::new(session, Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    h.step();
    h.step();
    crate::import::start_paths(&mut h.app, vec![dir.to_string_lossy().to_string()]).unwrap();
    let t0 = std::time::Instant::now();
    while h.app.import.is_some() && t0.elapsed() < IMPORT_TIMEOUT {
        h.step();
    }
    assert!(h.app.import.is_none(), "the import finished");
    // (read before the window settles: the toast runs out on the clock the steps advance)
    let toast = h.app.ui.toast.clone().map(|t| t.0).unwrap_or_default();
    h.settle(SETTLE);
    let _ = std::fs::remove_dir_all(&dir);
    toast
}

fn flat(shade: u8) -> impl Fn(usize, usize) -> [u8; 3] {
    move |_, _| [shade, 90, 60]
}

fn scan(x: usize, y: usize) -> [u8; 3] {
    [(x * 4 + 20) as u8, (y * 6 + 30) as u8, ((x + y) * 3 + 10) as u8]
}

#[test]
fn one_unmeasured_scan_says_why() {
    let toast = import("one", |dir| {
        write_png(&dir.join("flat.png"), flat(120));
        write_png(&dir.join("scan.png"), scan);
    });
    assert!(toast.contains("Imported 2 photos"), "{toast}");
    assert!(toast.contains("The scan could not be measured, so the film preset's levels are used: "), "{toast}");
    assert!(toast.contains("no tonal range"), "the reason: {toast}");
}

#[test]
fn several_unmeasured_scans_are_counted() {
    let toast = import("several", |dir| {
        write_png(&dir.join("a.png"), flat(100));
        write_png(&dir.join("b.png"), flat(140));
    });
    assert!(toast.contains("2 frames could not be measured, so the film preset's levels are used."), "{toast}");
}

#[test]
fn measured_scans_leave_no_note() {
    let toast = import("measured", |dir| write_png(&dir.join("scan.png"), scan));
    assert!(toast.contains("Imported 1 photo") && !toast.contains("measured"), "{toast}");
}
