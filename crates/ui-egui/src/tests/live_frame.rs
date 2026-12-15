//! The photo-movie frame dialog: a photo with a movie beside it opens the picker and saves the
//! chosen frame as a stacked photo; a photo without one says so and offers only Close.

use std::sync::Arc;
use std::time::Duration;

use lightcraft_engine::live::{FrameRequest, FrameRunner};
use serde_json::json;

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(60);

fn png(seed: u8) -> Vec<u8> {
    let data: Vec<[u8; 4]> = (0..48 * 32).map(|i| [(i % 48 * 5) as u8, (i / 48 * 7) as u8, seed, 255]).collect();
    let img = lightcraft_raster::Rgba8 { width: 48, height: 32, data };
    lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap()
}

/// A runner that writes a different small picture per frame: the whole strip (90 frames) for a strip
/// request, one picture for a single frame.
fn fake_runner() -> FrameRunner {
    Arc::new(|req: &FrameRequest| {
        if req.strip_edge.is_some() {
            let dir = req.out.parent().ok_or("no folder")?;
            for i in 0..90usize {
                std::fs::write(dir.join(format!("{i:04}.jpg")), png(i as u8)).map_err(|e| e.to_string())?;
            }
            return Ok(());
        }
        std::fs::write(&req.out, png((req.seconds * 40.0) as u8)).map_err(|e| e.to_string())
    })
}

/// A headless app with `IMG_1.png` imported and selected, and a movie beside it when `with_movie`.
fn app_with_photo(tag: &str, with_movie: bool) -> Headless {
    let dir = std::env::temp_dir().join(format!("lc-ui-live-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let still = dir.join("IMG_1.png");
    std::fs::write(&still, png(200)).unwrap();
    if with_movie {
        std::fs::write(dir.join("IMG_1.mov"), lightcraft_codecs::live::testdata::movie("8F3A1C52-0B7E-4D21-9A66-5C0E1D2B3F47", Some(300))).unwrap();
    }
    let mut s = lightcraft_engine::Session::new().with_fs();
    s.live_frames = Some(fake_runner());
    s.execute("library.import", &json!({"paths": [still.to_string_lossy()]})).unwrap();
    let app = LightcraftApp::new(s, Services { png: None, ..Default::default() });
    Headless::new(app, [1300.0, 900.0], 1.0)
}

fn painted(h: &Headless, part: &str) -> bool {
    h.painted_text().iter().any(|t| t.contains(part))
}

#[test]
fn a_photo_with_a_movie_opens_at_the_cameras_frame_and_saves_it_stacked_on_the_still() {
    let mut h = app_with_photo("save", true);
    let still = h.app.session.active().expect("imported photo is active");
    let r = h.request("ui.menu.invoke", json!({"id": "dialog.liveFrame"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    match &h.app.ui.dialog {
        // the movie names 0.5 s as the camera's choice
        Some(Dialog::LiveFrame { time, .. }) => assert!((time - 0.5).abs() < 1e-6, "{time}"),
        other => panic!("the frame dialog is not open: {other:?}"),
    }
    assert!(painted(&h, "Frame from Photo Movie"), "{:?}", h.painted_text());
    assert!(painted(&h, "Save as Photo"), "{:?}", h.painted_text());

    let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.ui.dialog.is_none(), "saving closes the dialog: {:?}", h.app.ui.dialog);
    let stack = h.app.session.catalog.stack_of(still).expect("the saved frame is stacked with the still");
    assert_eq!(stack.photos.len(), 2);
    assert_ne!(stack.top(), still, "the new frame is on top");
}

#[test]
fn a_photo_without_a_movie_says_so_and_has_nothing_to_save() {
    let mut h = app_with_photo("none", false);
    let r = h.request("ui.menu.invoke", json!({"id": "dialog.liveFrame"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(matches!(&h.app.ui.dialog, Some(Dialog::LiveFrame { info, .. }) if info["paired"] == false), "{:?}", h.app.ui.dialog);
    assert!(painted(&h, "no companion movie"), "{:?}", h.painted_text());
    assert!(!painted(&h, "Save as Photo"), "nothing to save: {:?}", h.painted_text());
    assert_eq!(h.app.session.catalog.photos().count(), 1);
}
