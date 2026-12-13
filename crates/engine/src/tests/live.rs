//! Live Photo commands: pairing a still with its movie, frame times, and saving a frame as a photo.
//! The frame extractor is a fake that writes a small PNG, so no ffmpeg is needed.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use lightcraft_codecs::live::testdata::movie;
use serde_json::{Value, json};

use crate::Session;
use crate::live::{FrameRequest, FrameRunner};

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-live-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn png(seed: u8) -> Vec<u8> {
    let data: Vec<[u8; 4]> = (0..48 * 32).map(|i| [(i % 48 * 5) as u8, (i / 48 * 7) as u8, seed, 255]).collect();
    let img = lightcraft_raster::Rgba8 { width: 48, height: 32, data };
    lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap()
}

/// A runner whose frame depends on the time asked for, so two times are two different photos.
fn fake_runner() -> FrameRunner {
    Arc::new(|req: &FrameRequest| std::fs::write(&req.out, png((req.seconds * 40.0) as u8)).map_err(|e| e.to_string()))
}

/// A session with `IMG_1.png` imported, and `IMG_1.mov` beside it when `with_movie`.
fn session(tag: &str, with_movie: bool) -> (Session, PathBuf) {
    let dir = temp_dir(tag);
    let still = dir.join("IMG_1.png");
    std::fs::write(&still, png(200)).unwrap();
    if with_movie {
        std::fs::write(dir.join("IMG_1.mov"), movie("8F3A1C52-0B7E-4D21-9A66-5C0E1D2B3F47", Some(300))).unwrap();
    }
    let mut s = Session::new().with_fs();
    s.live_frames = Some(fake_runner());
    s.execute("library.import", &json!({"paths": [still.to_string_lossy()]})).unwrap();
    (s, dir)
}

fn name_of(p: &Value) -> String {
    Path::new(p["path"].as_str().unwrap()).file_name().unwrap().to_string_lossy().into_owned()
}

#[test]
fn a_photo_with_a_same_named_movie_is_paired_and_reports_its_key_time() {
    let (mut s, _dir) = session("info", true);
    let info = s.execute("live.info", &json!({})).unwrap();
    assert_eq!(info["paired"], true);
    assert!((info["duration"].as_f64().unwrap() - 3.0).abs() < 1e-6);
    assert!((info["keyTime"].as_f64().unwrap() - 0.5).abs() < 1e-6);
    // the still (a PNG here) names no identifier, so the pairing rests on the name
    assert_eq!(info["verified"], false);
}

#[test]
fn a_photo_without_a_movie_says_why_instead_of_failing() {
    let (mut s, _dir) = session("none", false);
    let info = s.execute("live.info", &json!({})).unwrap();
    assert_eq!(info["paired"], false);
    assert!(info["reason"].as_str().is_some_and(|r| !r.is_empty()));
    assert!(s.execute("live.saveKeyFrame", &json!({"time": 0.5})).is_err());
}

#[test]
fn a_time_outside_the_movie_is_refused() {
    let (mut s, _dir) = session("range", true);
    for t in [-0.1, 3.5] {
        assert!(s.execute("live.frame", &json!({"time": t})).is_err(), "{t}");
        assert!(s.execute("live.saveKeyFrame", &json!({"time": t})).is_err(), "{t}");
    }
    assert!(s.execute("live.frame", &json!({})).is_err());
}

#[test]
fn a_saved_frame_becomes_a_photo_stacked_on_the_still() {
    let (mut s, dir) = session("save", true);
    let original = s.active().unwrap().0;
    let saved = s.execute("live.saveKeyFrame", &json!({"time": 1.5})).unwrap();
    assert_eq!(saved["duplicate"], false);
    assert_eq!(name_of(&saved), "IMG_1-Key-1500ms.png");
    assert!(dir.join("IMG_1-Key-1500ms.png").is_file());
    let new = lightcraft_catalog::PhotoId(saved["id"].as_u64().unwrap());
    assert_ne!(new.0, original);
    let stack = s.catalog.stack_of(new).expect("stacked");
    assert!(stack.photos.contains(&lightcraft_catalog::PhotoId(original)));
    assert_eq!(stack.top(), new);

    // the same frame again is the photo already there, and no second file stays behind
    let again = s.execute("live.saveKeyFrame", &json!({"id": original, "time": 1.5})).unwrap();
    assert_eq!(again["duplicate"], true);
    assert_eq!(again["id"], saved["id"]);
    assert!(!dir.join("IMG_1-Key-1500ms-2.png").exists());
}

#[test]
fn a_preview_frame_is_made_once_per_time() {
    let (mut s, _dir) = session("preview", true);
    let a = s.execute("live.frame", &json!({"time": 0.8})).unwrap();
    let path = PathBuf::from(a["path"].as_str().unwrap());
    assert!(path.is_file());
    // a second ask reads the cached file instead of running the extractor again
    s.live_frames = Some(Arc::new(|_: &FrameRequest| Err("must not run".into())));
    let b = s.execute("live.frame", &json!({"time": 0.8})).unwrap();
    assert_eq!(a["path"], b["path"]);
}

#[test]
fn a_strip_holds_every_frame_and_is_made_only_once() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let dir = temp_dir("strip");
    let movie = dir.join("clip.mov");
    std::fs::write(&movie, movie_bytes()).unwrap();
    let runs = Arc::new(AtomicUsize::new(0));
    let counted = runs.clone();
    let run: FrameRunner = Arc::new(move |req: &FrameRequest| {
        counted.fetch_add(1, Ordering::SeqCst);
        let out = req.out.parent().unwrap();
        for i in 0..5 {
            std::fs::write(out.join(format!("{i:04}.jpg")), png(i as u8)).map_err(|e| e.to_string())?;
        }
        Ok(())
    });
    let strip = crate::live::make_strip(&run, &movie).unwrap();
    assert!(crate::live::strip_done(&strip));
    assert!((0..5).all(|i| crate::live::strip_frame_ready(&strip, i)));
    assert!(!crate::live::strip_frame_ready(&strip, 5));
    // asking again reads the cache
    assert_eq!(crate::live::make_strip(&run, &movie).unwrap(), strip);
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    let _ = std::fs::remove_dir_all(&strip);
}

#[test]
fn a_frame_is_ready_only_once_the_one_after_it_exists() {
    let dir = temp_dir("ready");
    std::fs::write(crate::live::strip_frame_path(&dir, 0), b"x").unwrap();
    // the last file written may still be growing
    assert!(!crate::live::strip_frame_ready(&dir, 0));
    std::fs::write(crate::live::strip_frame_path(&dir, 1), b"x").unwrap();
    assert!(crate::live::strip_frame_ready(&dir, 0));
    assert!(!crate::live::strip_frame_ready(&dir, 1));
}

#[test]
fn a_time_snaps_to_the_frame_shown_then() {
    let pair = crate::live::Pair {
        movie: "m.mov".into(),
        info: lightcraft_codecs::live::LiveVideo {
            content_id: None,
            duration: 1.0,
            still_time: None,
            width: 0,
            height: 0,
            frame_rate: None,
            frames: 3,
            frame_times: vec![0.0, 0.4, 0.7],
        },
        still_id: None,
        verified: false,
    };
    assert_eq!(pair.snap(-1.0), (0, 0.0));
    assert_eq!(pair.snap(0.39), (0, 0.0));
    assert_eq!(pair.snap(0.4), (1, 0.4));
    assert_eq!(pair.snap(0.69), (1, 0.4));
    assert_eq!(pair.snap(5.0), (2, 0.7));
}

fn movie_bytes() -> Vec<u8> {
    movie("ABC", None)
}
