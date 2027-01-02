//! AI masks without the SAM 3 model: Sky uses legacy detection; Object / Describe return an error that
//! comes back at once, nothing waits on the network or the model, a damaged model is an error
//! (not a crash or a stuck "busy"), and the download command needs consent and fails cleanly.
//! No test touches the internet: downloads go to a local server.

use std::time::{Duration, Instant};

use serde_json::json;

use crate::Session;
use crate::segment::{NOT_INSTALLED, Segmenter};

#[test]
fn sky_uses_legacy_detection_without_sam() {
    use lightcraft_develop::{MaskOp, MaskShape};
    if let Some(remote) = Session::with_demo().segmenter.remote_endpoint() {
        lightcraft_testkit::skip!(Model, "LIGHTCRAFT_SAM3_REMOTE is set ({remote}), so Sky uses the remote SAM 3 worker");
        return;
    }
    for background in [false, true] {
        for dir in [None, Some(tmp(&format!("sky-missing-{background}")))] {
            let mut s = Session::with_demo();
            s.segmenter.background = background;
            s.segmenter.dir = dir;
            let id = s.active().unwrap();
            let r = s.execute("mask.add", &json!({"kind": "sky", "name": "Sky"})).unwrap();
            assert_ne!(r["pending"], true);
            assert_eq!(r["legacySky"], true);
            assert_eq!(s.develop_of(id).unwrap().masks[0].components[0].shape, MaskShape::Sky);
            for (op, expected) in [("add", MaskOp::Add), ("subtract", MaskOp::Subtract), ("intersect", MaskOp::Intersect)] {
                let r = s.execute("mask.addComponent", &json!({"kind": "sky", "op": op, "invert": true})).unwrap();
                assert_eq!(r["legacySky"], true);
                let d = s.develop_of(id).unwrap();
                let c = d.masks[0].components.last().unwrap();
                assert_eq!(c.shape, MaskShape::Sky);
                assert_eq!(c.op, expected);
                assert!(c.invert);
            }
            let d = s.develop_of(id).unwrap();
            s.execute("edit.undo", &json!({})).unwrap();
            assert_eq!(s.develop_of(id).unwrap().masks[0].components.len(), 3);
            s.execute("edit.redo", &json!({})).unwrap();
            assert_eq!(s.develop_of(id).unwrap(), d);
            assert!(!s.segmenter.busy());
            assert!(!s.segmenter.download_status().running);
            // Describe remains an explicit model request, even for the same word.
            assert!(s.execute("mask.add", &json!({"kind": "prompt", "text": "sky"})).is_err());
        }
    }
}

/// Without SAM 3, Subject and Background keep their legacy estimate (as saved masks always do)
/// and say so (`legacySubject`), for a new mask and a component alike.
#[test]
fn subject_and_background_use_the_legacy_estimate_without_sam() {
    use lightcraft_develop::MaskShape;
    if let Some(remote) = Session::with_demo().segmenter.remote_endpoint() {
        lightcraft_testkit::skip!(Model, "LIGHTCRAFT_SAM3_REMOTE is set ({remote}), so Subject uses the remote SAM 3 worker");
        return;
    }
    for (kind, shape) in [("subject", MaskShape::Subject), ("background", MaskShape::Background)] {
        let mut s = Session::with_demo();
        s.segmenter.dir = Some(tmp(&format!("{kind}-missing")));
        let id = s.active().unwrap();
        let r = s.execute("mask.add", &json!({"kind": kind})).unwrap();
        assert_eq!(r["legacySubject"], true, "{kind}: {r}");
        assert!(r.get("legacySky").is_none());
        assert_ne!(r["pending"], true);
        assert_eq!(s.develop_of(id).unwrap().masks[0].components[0].shape, shape);
        let r = s.execute("mask.addComponent", &json!({"kind": kind, "op": "add"})).unwrap();
        assert_eq!(r["legacySubject"], true);
        assert_eq!(s.develop_of(id).unwrap().masks[0].components[1].shape, shape);
    }
}

#[cfg(feature = "sam")]
#[test]
fn sky_uses_an_installed_model_and_reports_inference_errors() {
    let mut s = Session::with_demo();
    s.segmenter.background = true;
    let dir = damaged_model("sky-installed");
    s.segmenter.dir = Some(dir.clone());
    assert!(s.segmenter.installed());
    let r = s.execute("mask.add", &json!({"kind": "sky"})).unwrap();
    assert_eq!(r["pending"], true);
    let messages = settle(&mut s, Duration::from_secs(60));
    assert!(!messages.is_empty());
    assert!(s.develop_of(s.active().unwrap()).unwrap().masks.is_empty(), "an installed but damaged model must not silently use a heuristic");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn sky_stores_a_prompt_mask_that_replays_without_the_model() {
    use lightcraft_develop::{MaskOp, MaskShape, SegMask};
    for background in [false, true] {
        let mut s = Session::with_demo();
        s.segmenter.background = background;
        let id = s.active().unwrap();
        let seg = SegMask::from_logits(4, &[8.0; 16]);
        let r = s.execute("mask.add", &json!({"kind": "sky", "name": "Evening sky", "seg": seg})).unwrap();
        assert!(r.get("legacySky").is_none(), "a stored SAM sky mask used no fallback");
        let d = s.develop_of(id).unwrap();
        assert_eq!(d.masks[0].name, "Evening sky");
        assert!(matches!(&d.masks[0].components[0].shape, MaskShape::Prompt { text, seg: Some(stored), .. } if text == "sky" && stored == &seg));
        for (op, expected) in [("add", MaskOp::Add), ("subtract", MaskOp::Subtract), ("intersect", MaskOp::Intersect)] {
            s.execute("mask.addComponent", &json!({"kind": "sky", "op": op, "seg": seg, "invert": true})).unwrap();
            let d = s.develop_of(id).unwrap();
            let c = d.masks[0].components.last().unwrap();
            assert_eq!(c.op, expected);
            assert!(c.invert);
            assert!(matches!(&c.shape, MaskShape::Prompt { text, seg: Some(_), .. } if text == "sky"));
        }
        let d = s.develop_of(id).unwrap();
        let saved = serde_json::to_value(&d.masks).unwrap();
        let restored: Vec<lightcraft_develop::Mask> = serde_json::from_value(saved).unwrap();
        assert_eq!(restored, d.masks);
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(s.develop_of(id).unwrap().masks[0].components.len(), 3);
        s.execute("edit.redo", &json!({})).unwrap();
        assert_eq!(s.develop_of(id).unwrap().masks, restored);
        // Legacy saved sky edits retain their DNG-matte / heuristic renderer.
        let legacy: MaskShape = serde_json::from_value(json!({"kind": "sky"})).unwrap();
        assert_eq!(legacy, MaskShape::Sky);
        assert!(!s.segmenter.busy());
    }
}

fn tmp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("lc-sam3-engine-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

/// A folder that looks installed but holds no usable model.
pub(super) fn damaged_model(name: &str) -> std::path::PathBuf {
    let d = tmp(name);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("model.safetensors"), b"\x10\x00\x00\x00\x00\x00\x00\x00{not json at all}").unwrap();
    std::fs::write(d.join("vocab.json"), b"{}").unwrap();
    std::fs::write(d.join("merges.txt"), b"#version: 0.2\n").unwrap();
    d
}

/// Poll until the worker is idle (or `limit` passes), collecting messages.
fn settle(s: &mut Session, limit: Duration) -> Vec<String> {
    let t = Instant::now();
    let mut messages = Vec::new();
    loop {
        let p = s.segment_poll();
        messages.extend(p.messages);
        if !s.segmenter.busy() && !s.segmenter.detail_busy() {
            messages.extend(s.segment_poll().messages);
            return messages;
        }
        assert!(t.elapsed() < limit, "the worker never finished");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn status_and_model_commands_without_the_model() {
    let mut s = Session::with_demo();
    let st = s.execute("segment.model.status", &json!({})).unwrap();
    assert_eq!(st["available"], Segmenter::AVAILABLE);
    assert_eq!(st["installed"], false);
    assert_eq!(st["download"]["running"], false);
    assert!(st["license"].as_str().unwrap().contains("SAM License"));
    // where it runs: nowhere yet (no model loaded), and nothing timed
    if Segmenter::AVAILABLE {
        let b = &st["backend"];
        assert!(b["device"].is_null() && b["encodeMs"].is_null() && b["analyzeMs"].is_null(), "{b}");
        // the GPU switches show before the model loads (candle on Metal: only the environment switches govern it)
        #[cfg(feature = "sam")]
        let metal = lightcraft_segment::metal_usable().is_ok();
        #[cfg(not(feature = "sam"))]
        let metal = false;
        let off = if metal { lightcraft_gpu::env_off_reason().map(str::to_string) } else { lightcraft_gpu::switched_off() };
        assert_eq!(b["fallback"].as_str(), off.as_deref(), "{b}");
    } else {
        assert!(st["backend"].is_null());
    }
    assert_eq!(st["runOn"], "auto");
    // downloading needs the user's consent, and names the size and the licence
    let e = s.execute("segment.model.download", &json!({})).unwrap_err().to_string();
    assert!(e.contains("acknowledged") && e.contains("SAM License") && e.contains("GB"), "{e}");
    let e = s.execute("segment.model.download", &json!({"acknowledged": "yes"})).unwrap_err().to_string();
    assert!(e.contains("acknowledged"), "{e}");
    assert_eq!(s.execute("segment.model.cancel", &json!({})).unwrap()["cancelled"], false);
    if !Segmenter::AVAILABLE {
        assert!(s.execute("segment.model.download", &json!({"acknowledged": true})).is_err());
        return;
    }
    // no folder, then no download location: clear errors, nothing started
    let e = s.execute("segment.model.download", &json!({"acknowledged": true})).unwrap_err().to_string();
    assert!(e.contains("no folder"), "{e}");
    let dir = tmp("nomirrors");
    s.segmenter.dir = Some(dir.clone());
    s.segmenter.mirrors_file = Some(dir.join("none.txt"));
    if s.segmenter.mirrors().is_empty() {
        let e = s.execute("segment.model.download", &json!({"acknowledged": true})).unwrap_err().to_string();
        assert!(e.contains("LIGHTCRAFT_SAM3_MIRRORS"), "{e}");
    }
    assert!(!s.segmenter.download_status().running);
}

#[cfg(feature = "sam")]
#[test]
fn a_failing_download_ends_with_an_error_and_never_blocks() {
    use std::io::{BufRead, BufReader, Write};
    // a local mirror that has nothing; its first answer waits until the test has made its second
    // request, so the download is still running then however the threads are scheduled (a 404 at
    // once could end it before, and the second request would rightly start a new one)
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/sam3", l.local_addr().unwrap());
    let (release, released) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        let mut first = Some(released);
        for mut c in l.incoming().flatten() {
            let mut r = BufReader::new(c.try_clone().unwrap());
            let mut line = String::new();
            while r.read_line(&mut line).unwrap_or(0) > 2 {
                line.clear();
            }
            if let Some(released) = first.take() {
                let _ = released.recv_timeout(Duration::from_secs(10));
            }
            let _ = c.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 13\r\nConnection: close\r\n\r\n<h1>404</h1>\n");
        }
    });
    let dir = tmp("download404");
    let mirrors = dir.with_extension("mirrors.txt");
    std::fs::write(&mirrors, format!("# test mirror\n{base}\n")).unwrap();
    let mut s = Session::with_demo();
    s.segmenter.dir = Some(dir.clone());
    s.segmenter.mirrors_file = Some(mirrors.clone());
    let t = Instant::now();
    let r = s.execute("segment.model.download", &json!({"acknowledged": true})).unwrap();
    assert_eq!(r["started"], true);
    assert!(t.elapsed() < Duration::from_secs(1), "starting a download returns at once");
    // a second request while it runs starts nothing
    let again = s.execute("segment.model.download", &json!({"acknowledged": true})).unwrap();
    assert!(again["started"] == false || again["downloading"] == false);
    let _ = release.send(());
    let t = Instant::now();
    while s.segmenter.download_status().running {
        assert!(t.elapsed() < Duration::from_secs(30), "the download never ended");
        // AI mask requests meanwhile: an error at once, never a wait
        let q = Instant::now();
        let e = s.execute("mask.add", &json!({"kind": "prompt", "text": "sky"})).unwrap_err().to_string();
        assert!(e.contains(NOT_INSTALLED), "{e}");
        assert!(q.elapsed() < Duration::from_millis(500));
        std::thread::sleep(Duration::from_millis(20));
    }
    let st = s.segmenter.download_status();
    assert!(!st.finished);
    assert!(!st.cancelled, "a failure is not a cancel");
    let e = st.error.unwrap();
    assert!(e.contains("not found"), "{e}");
    assert!(!s.segmenter.installed());
    // nothing was left behind under a real name, and no error page was saved
    for f in ["model.safetensors", "vocab.json", "merges.txt", "vocab.json.part"] {
        assert!(!dir.join(f).exists(), "{f}");
    }
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_file(&mirrors);
}

/// The app (background mode) never waits: with the model missing every request fails at once;
/// with a damaged model the requests are queued, fail on the worker, and come back as messages.
#[test]
fn background_requests_never_wait_and_failures_come_back_as_messages() {
    let mut s = Session::with_demo();
    s.segmenter.background = true;
    let id = s.active().unwrap();
    s.segmenter.dir = Some(tmp("missing"));
    for (cmd, p) in [("mask.add", json!({"kind": "object"})), ("mask.add", json!({"kind": "prompt", "text": "sky"})), ("segment.prepare", json!({}))]
    {
        let t = Instant::now();
        let e = s.execute(cmd, &p).unwrap_err().to_string();
        assert!(t.elapsed() < Duration::from_millis(500), "{cmd}");
        if Segmenter::AVAILABLE {
            assert!(e.starts_with(NOT_INSTALLED), "{cmd}: {e}");
        } else {
            assert!(e.contains("not available"), "{cmd}: {e}");
        }
    }
    assert!(s.develop_of(id).unwrap().masks.is_empty());
    if !Segmenter::AVAILABLE {
        return;
    }
    // a model folder whose weights are damaged
    let dir = damaged_model("damaged");
    s.segmenter.dir = Some(dir.clone());
    assert!(s.segmenter.installed());
    let t = Instant::now();
    s.execute("mask.add", &json!({"kind": "object"})).unwrap();
    let r = s.execute("mask.objectPoint", &json!({"x": 0.5, "y": 0.5})).unwrap();
    assert_eq!(r["pending"], true);
    assert!(s.segmenter.pending_clicks().is_some_and(|p| p.hint.len() == 1));
    // a second click while the first is on its way builds on it
    let r = s.execute("mask.objectPoint", &json!({"x": 0.6, "y": 0.5, "exclude": true})).unwrap();
    assert_eq!((r["include"].as_u64(), r["exclude"].as_u64()), (Some(1), Some(1)));
    let r = s.execute("mask.add", &json!({"kind": "prompt", "text": "the sky"})).unwrap();
    assert_eq!(r["pending"], true);
    assert!(t.elapsed() < Duration::from_secs(1), "nothing waited for the model: {:?}", t.elapsed());
    let messages = settle(&mut s, Duration::from_secs(60));
    assert!(!messages.is_empty() && messages.iter().all(|m| !m.is_empty()), "{messages:?}");
    assert!(messages.iter().any(|m| m.contains("model.safetensors") || m.contains("SAM 3")), "{messages:?}");
    assert!(s.segmenter.pending_clicks().is_none());
    // the Object mask is there, without a selection; no Describe mask was made from nothing
    let d = s.develop_of(id).unwrap();
    assert_eq!(d.masks.len(), 1);
    assert!(matches!(&d.masks[0].components[0].shape, lightcraft_develop::MaskShape::Object { seg: None, .. }));
    assert!(!s.segmenter.busy() && !s.segmenter.loaded());
    let _ = std::fs::remove_dir_all(&dir);
}

/// CLI / MCP (waiting mode): a damaged model is an error from the command, quickly.
#[test]
fn waiting_requests_with_a_damaged_model_are_errors() {
    if !Segmenter::AVAILABLE {
        return;
    }
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let dir = damaged_model("damaged-wait");
    s.segmenter.dir = Some(dir.clone());
    let e = s.execute("mask.add", &json!({"kind": "prompt", "text": "sky"})).unwrap_err().to_string();
    assert!(e.contains("model.safetensors") || e.contains("SAM 3"), "{e}");
    let e = s.execute("mask.add", &json!({"kind": "object", "points": [[0.5, 0.5]]})).unwrap_err().to_string();
    assert!(!e.is_empty());
    assert!(s.develop_of(id).unwrap().masks.is_empty());
    assert!(!s.segmenter.busy());
    // a stored segmentation needs no model at all (replayed or pasted masks)
    let seg = serde_json::to_value(lightcraft_develop::SegMask::from_logits(4, &[5.0; 16])).unwrap();
    s.segmenter.dir = None;
    s.execute("mask.add", &json!({"kind": "prompt", "text": "sky", "seg": seg})).unwrap();
    assert_eq!(s.develop_of(id).unwrap().masks.len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Too many clicks on one Object selection are refused, not sent to the model.
#[test]
fn object_clicks_are_capped() {
    if !Segmenter::AVAILABLE {
        return;
    }
    let mut s = Session::with_demo();
    s.segmenter.background = true;
    let dir = damaged_model("clicks");
    s.segmenter.dir = Some(dir.clone());
    let id = s.active().unwrap();
    let mut d = (*s.develop_of(id).unwrap()).clone();
    let many = vec![lightcraft_geom::Point::new(0.5, 0.5); crate::segment::MAX_CLICKS];
    d.masks.push(lightcraft_develop::Mask {
        id: 1,
        components: vec![lightcraft_develop::MaskComponent {
            name: None,
            op: lightcraft_develop::MaskOp::Add,
            invert: false,
            shape: lightcraft_develop::MaskShape::Object { hint: many, exclude: vec![], seg: None, detail: vec![], edge: 0.0 },
        }],
        ..Default::default()
    });
    s.set_develop(id, d, "test").unwrap();
    s.active_mask = Some(1);
    let e = s.execute("mask.objectPoint", &json!({"x": 0.5, "y": 0.5})).unwrap_err().to_string();
    assert!(e.contains("at most"), "{e}");
    assert!(!s.segmenter.busy());
    let _ = std::fs::remove_dir_all(&dir);
}

/// In background mode a new Object mask with too many clicks is refused up front, not queued.
#[test]
fn background_object_clicks_over_the_cap_are_refused_before_queueing() {
    if !Segmenter::AVAILABLE {
        return;
    }
    let mut s = Session::with_demo();
    s.segmenter.background = true;
    let dir = damaged_model("later-clicks");
    s.segmenter.dir = Some(dir.clone());
    let id = s.active().unwrap();
    let points: Vec<_> = (0..=crate::segment::MAX_CLICKS).map(|_| json!([0.5, 0.5])).collect();
    let e = s.execute("mask.add", &json!({"kind": "object", "points": points})).unwrap_err().to_string();
    assert!(e.contains("at most"), "{e}");
    assert!(s.develop_of(id).unwrap().masks.is_empty());
    assert!(!s.segmenter.busy());
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "sam")]
#[test]
fn a_running_model_download_shows_in_activity_and_cancels() {
    use std::io::{BufRead, BufReader, ErrorKind, Write};

    let timeout = Duration::from_secs(10);
    // The test owns the mirror sockets, so they close even if an assertion fails.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}/sam3", listener.local_addr().unwrap());
    let dir = tmp("download-activity");
    let mirrors = dir.with_extension("activity-mirrors.txt");
    std::fs::write(&mirrors, format!("# test mirror\n{base}\n")).unwrap();
    let mut s = Session::with_demo();
    s.segmenter.dir = Some(dir.clone());
    s.segmenter.mirrors_file = Some(mirrors.clone());
    assert!(s.segmenter.mirrors().as_slice() == [base], "the test mirror must be the only mirror; unset LIGHTCRAFT_SAM3_MIRRORS");
    assert_eq!(s.execute("segment.model.download", &json!({"acknowledged": true})).unwrap()["started"], true);
    let rows = s.activity.list();
    assert_eq!(rows.len(), 1, "{:?}", s.segmenter.download_status());
    assert_eq!((rows[0].kind, rows[0].label.as_str(), rows[0].detail.as_str()), ("download", "Downloading model", "SAM 3"));
    assert_eq!(rows[0].unit, crate::activity::Unit::Bytes);
    assert!(rows[0].cancellable);

    let t = Instant::now();
    let peer = loop {
        match listener.accept() {
            Ok((peer, _)) => break peer,
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                let st = s.segmenter.download_status();
                assert!(st.running && t.elapsed() < timeout, "the download never connected: {st:?}");
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => panic!("could not accept the download connection: {e}"),
        }
    };
    peer.set_nonblocking(false).unwrap();
    peer.set_read_timeout(Some(timeout)).unwrap();
    peer.set_write_timeout(Some(timeout)).unwrap();
    let mut peer = BufReader::new(peer);
    let first = lightcraft_segment::fetch::SAM3_FILES.first().unwrap();
    let mut line = String::new();
    peer.read_line(&mut line).unwrap();
    assert!(line.starts_with(&format!("GET /sam3/{} ", first.name)), "unexpected first download request");
    loop {
        line.clear();
        assert_ne!(peer.read_line(&mut line).unwrap(), 0, "the download closed before sending its request");
        if line == "\r\n" {
            break;
        }
    }
    // Send a valid header and one body byte. Hold the rest until the downloader has cancelled.
    write!(peer.get_mut(), "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n ", first.size.unwrap()).unwrap();
    let t = Instant::now();
    loop {
        let st = s.segmenter.download_status();
        assert!(st.running, "the download stopped before cancellation: {st:?}");
        if st.done > 0 {
            break;
        }
        assert!(t.elapsed() < timeout, "the download never received the body: {st:?}");
        std::thread::sleep(Duration::from_millis(10));
    }

    s.execute("activity.cancel", &json!({"id": rows[0].id})).unwrap();
    let t = Instant::now();
    while s.segmenter.download_status().running || !s.activity.list().is_empty() {
        assert!(t.elapsed() < timeout, "the download never stopped");
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(peer);
    let st = s.segmenter.download_status();
    assert!(st.cancelled, "the app tells a cancel by the flag (#1046): {st:?}");
    let e = st.error.unwrap_or_default();
    assert!(e.contains("cancelled"), "{e}");
    assert!(!s.segmenter.installed());
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_file(&mirrors);
}

/// Frontends decide on the error's kind, not its words (#1046): a missing model is
/// `ModelMissing(Sam3)` whether the app queues requests (background) or a command waits (CLI, MCP);
/// a build without AI masks is not a missing model (there is nothing to download).
#[test]
fn a_missing_model_is_model_missing_by_kind() {
    use crate::{AiModel, ErrorKind};
    for background in [true, false] {
        let mut s = Session::with_demo();
        s.segmenter.background = background;
        s.segmenter.dir = Some(tmp(&format!("kind-{background}")));
        for (cmd, p) in
            [("mask.add", json!({"kind": "object"})), ("mask.add", json!({"kind": "prompt", "text": "sky"})), ("segment.prepare", json!({}))]
        {
            let e = s.execute(cmd, &p).unwrap_err();
            if Segmenter::AVAILABLE {
                assert_eq!(e.kind(), ErrorKind::ModelMissing(AiModel::Sam3), "{cmd} (background {background}): {e}");
                assert!(e.to_string().starts_with(NOT_INSTALLED), "the message is unchanged: {e}");
            } else {
                assert_eq!(e.kind(), ErrorKind::Other, "{cmd}: {e}");
            }
        }
    }
}

/// Where SAM 3 runs is the user's choice (`segment.settings`), shown by `segment.model.status`, kept in the settings
/// file and read back by the next session; a bad value is refused and changes nothing.
#[test]
fn the_choice_of_where_ai_masks_run_is_kept() {
    let dir = tmp("runon");
    let file = dir.join("models").join("sam3-settings.json");
    let mut s = Session::with_demo();
    s.segmenter.settings_file = Some(file.clone());
    assert_eq!(s.execute("segment.settings", &json!({})).unwrap()["runOn"], "auto");
    assert_eq!(s.execute("segment.settings", &json!({"runOn": "cpu"})).unwrap()["runOn"], "cpu");
    let st = s.execute("segment.model.status", &json!({})).unwrap();
    assert_eq!(st["runOn"], "cpu");
    if Segmenter::AVAILABLE {
        assert_eq!(st["backend"]["fallback"], crate::segment::CPU_CHOSEN, "{st}");
    }
    let e = s.execute("segment.settings", &json!({"runOn": "gpu"})).unwrap_err().to_string();
    assert!(e.contains("auto or cpu"), "{e}");
    assert_eq!(s.segmenter.run_on(), crate::segment::RunOn::Cpu);
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(saved["runOn"], "cpu");
    // the next session reads it; a damaged file is Automatic
    let mut again = Session::with_demo();
    again.segmenter.settings_file = Some(file.clone());
    again.segmenter.load_settings();
    assert_eq!(again.segmenter.run_on(), crate::segment::RunOn::Cpu);
    std::fs::write(&file, b"{not json").unwrap();
    again.segmenter.load_settings();
    assert_eq!(again.segmenter.run_on(), crate::segment::RunOn::Auto);
    // without a settings file the choice holds for the session
    let mut memory = Session::with_demo();
    assert_eq!(memory.execute("segment.settings", &json!({"runOn": "cpu"})).unwrap()["runOn"], "cpu");
    let _ = std::fs::remove_dir_all(dir);
}

/// Lens Blur's Find Subject creates a focus-only Object mask, so a remembered Object effect
/// (sliders or Color Mixer) must not leak onto it or its intermediate "Add Mask" undo step (#7743).
#[cfg(feature = "sam")]
#[test]
fn lens_blur_find_subject_leaves_remembered_effect_off_its_focus_mask() {
    use lightcraft_develop::{LocalAdjustments, Mixer, SegMask};
    if let Some(remote) = Session::with_demo().segmenter.remote_endpoint() {
        lightcraft_testkit::skip!(Model, "LIGHTCRAFT_SAM3_REMOTE is set ({remote}), so Find Subject uses the remote SAM 3 worker");
        return;
    }
    let mut s = Session::with_demo();
    s.segmenter.background = true;
    let dir = damaged_model("find-subject-no-effect");
    s.segmenter.dir = Some(dir.clone());
    let id = s.active().unwrap();

    // Save an effect carrying both local sliders and a non-neutral Color Mixer, and remember it for Object masks.
    let seed = s.execute("mask.add", &json!({"kind": "radial"})).unwrap()["activeMask"].as_u64().unwrap();
    s.execute("mask.adjust", &json!({"id": seed, "values": {"exposure": 1.25}})).unwrap();
    let mut mixer = Mixer::default();
    mixer.red.sat = 45.0;
    mixer.blue.hue = -30.0;
    s.execute("mask.setColorSection", &json!({"id": seed, "section": "mixer", "value": mixer})).unwrap();
    s.execute("mask.saveEffect", &json!({"id": seed, "name": "Warm Object"})).unwrap();
    s.execute("mask.delete", &json!({"id": seed})).unwrap();
    s.execute("mask.toolEffect", &json!({"tool": "object", "name": "Warm Object"})).unwrap();

    // An ordinary Object mask still inherits the remembered sliders and Color Mixer.
    let seg = SegMask::from_logits(4, &[8.0; 16]);
    let r = s.execute("mask.add", &json!({"kind": "object", "points": [[0.5, 0.5]], "seg": seg})).unwrap();
    let ordinary = u32::try_from(r["activeMask"].as_u64().unwrap()).unwrap();
    let d = s.develop_of(id).unwrap();
    let ordinary_mask = d.masks.iter().find(|m| m.id == ordinary).unwrap();
    assert_eq!(ordinary_mask.adjust.exposure, 1.25);
    assert_eq!(ordinary_mask.mixer, mixer);

    // Find Subject creates a focus-only mask with neither sliders nor Color Mixer.
    let r = s.execute("lensBlur.findSubject", &json!({})).unwrap();
    assert_eq!(r["pending"], true);
    let subject = u32::try_from(r["mask"].as_u64().unwrap()).unwrap();
    let d = s.develop_of(id).unwrap();
    assert_eq!(d.lens_blur.focus_mask, Some(subject));
    let focus_mask = d.masks.iter().find(|m| m.id == subject).unwrap();
    assert_eq!(focus_mask.adjust, LocalAdjustments::default());
    assert_eq!(focus_mask.mixer, Mixer::default());

    // Undoing "Lens Blur Subject" back to the intermediate "Add Mask" step leaves the mask clean too.
    s.execute("edit.undo", &json!({})).unwrap();
    let d = s.develop_of(id).unwrap();
    let intermediate = d.masks.iter().find(|m| m.id == subject).unwrap();
    assert_eq!(intermediate.adjust, LocalAdjustments::default());
    assert_eq!(intermediate.mixer, Mixer::default());

    let _ = settle(&mut s, Duration::from_secs(60));
    let _ = std::fs::remove_dir_all(dir);
}
