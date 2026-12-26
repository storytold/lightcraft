use lightcraft_segment::remote::{Operation, Request, read_frame};
use std::io::Cursor;

#[test]
fn rejects_unbounded_and_truncated_frames() {
    assert!(read_frame(&mut Cursor::new(u32::MAX.to_be_bytes()), 1024).is_err());
    assert!(read_frame(&mut Cursor::new([0, 0, 0, 3, 1]), 1024).is_err());
}

#[test]
fn validates_images_and_prompt_boundaries() {
    let request = |width, height, operation| Request { width, height, temporary: false, operation };
    assert!(request(1009, 1, Operation::Prepare).validate().is_err());
    assert!(request(0, 1, Operation::Prepare).validate().is_err());
    assert!(request(0, 0, Operation::Text("dog".into())).validate().is_ok());
    assert!(request(4, 3, Operation::Clicks(vec![[0.5, 0.5, 1.0]])).validate().is_ok());
    assert!(request(4, 3, Operation::Clicks(vec![[1.5, 0.5, 1.0]])).validate().is_err());
    assert!(request(4, 3, Operation::Clicks(vec![[0.5, f32::NAN, 1.0]])).validate().is_err());
    assert!(request(4, 3, Operation::Clicks(vec![[0.5, 0.5, 0.0]])).validate().is_err());
    assert!(request(4, 3, Operation::Text(" ".into())).validate().is_err());
    // Find Subject: with or without the camera's focus point, which must lie in the photo
    assert!(request(4, 3, Operation::Subject(None)).validate().is_ok());
    assert!(request(4, 3, Operation::Subject(Some([0.3, 0.7]))).validate().is_ok());
    for bad in [[1.5, 0.5], [0.5, -0.1], [f32::NAN, 0.5], [0.5, f32::INFINITY]] {
        assert!(request(4, 3, Operation::Subject(Some(bad))).validate().is_err(), "{bad:?}");
    }
}

/// The standalone worker asks `metal_usable` before candle touches Metal (#2251). Where the answer is no (not a Mac, an
/// Intel Mac, a macOS before 15) it exits with that reason, without a panic; where it is yes it sets up Metal and stops
/// at the missing model files, or says Metal set-up failed. On a Mac this runs that Mac's real answer.
#[test]
fn the_worker_says_why_before_it_touches_metal() {
    let dir = std::env::temp_dir().join(format!("lightcraft-sam3-worker-no-model-{}", std::process::id()));
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_lightcraft-sam3-worker")).arg(&dir).arg("127.0.0.1:0").output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "an error, not a panic: {err}");
    match lightcraft_segment::metal_usable() {
        Err(why) => assert!(err.contains("can't serve SAM 3 on Metal") && err.contains(why), "{err}"),
        // an approved Mac whose Metal set-up fails says so, before it looks for the model
        Ok(()) if !lightcraft_segment::best_device().is_metal() => assert!(err.contains("couldn't set up Metal"), "{err}"),
        Ok(()) => assert!(err.contains("SAM model files are missing"), "{err}"),
    }
}
