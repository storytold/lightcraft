//! Persistent library: commands survive a restart (with and without a clean close).

use serde_json::json;

use crate::Session;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("lc-engine-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn open(dir: &std::path::Path, seed: bool) -> Session {
    let mut s = Session::new();
    s.open_library(dir, seed).unwrap();
    s
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn completed_smart_preview_readings_survive_close_and_library_replacement_without_a_frame() {
    use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
    use std::sync::{Arc, Mutex};

    for finish in ["replace", "switch", "close", "headless"] {
        let root = crate::tests::TestDir::new("smart-white-handoff");
        let dir = root.join("library");
        let mut s = open(&dir, false);
        let id = PhotoId(1);
        let path = root.join("original.arw").to_string_lossy().into_owned();
        std::fs::write(&path, b"original").unwrap();
        let mut photo = Photo::new(id, Source::File { path: path.clone() }, "original.arw", "ARW", 32, 24, "");
        photo.kind = MediaKind::Raw;
        photo.content_hash = crate::cmd::missing::file_hash(&path);
        photo.source_relative_wb = Some(false);
        photo.as_shot_wb = Some((6500.0, 0.0));
        s.commit("Add", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        // Release the decoder only after execute has done its final drain.
        let gate = Arc::new(Mutex::new(()));
        let worker = gate.clone();
        s.media.file_loader = Some(Arc::new(move |_, _, _| {
            let _guard = worker.lock().unwrap();
            let info = lightcraft_pipeline::SourceInfo { raw: true, as_shot_temp: 5100.0, as_shot_tint: 3.0, ..Default::default() };
            Ok((lightcraft_raster::Rgb32f::new(32, 24), info))
        }));
        let hold = gate.lock().unwrap();
        s.execute("library.smartPreviews", &json!({"id": id.0, "background": true})).unwrap();
        drop(hold);
        let started = std::time::Instant::now();
        while s.preview_build.as_ref().unwrap().running() {
            assert!(started.elapsed() < std::time::Duration::from_secs(15));
            std::thread::yield_now();
        }
        assert_eq!(s.catalog.photo(id).unwrap().as_shot_wb, Some((6500.0, 0.0)));
        s.commit("Rate", Op::SetRating { id, rating: 3 }).unwrap();
        let pending = s.pending_log.len();
        assert!(pending > 0);
        let other = root.join("other");
        let finish_session = |s: &mut Session| match finish {
            "replace" => s.open_library(&other, false).map(|_| ()),
            "switch" => s.switch_library(&other).map(|_| ()),
            "close" => s.close_library(),
            _ => s.finish_headless_previews(),
        };
        let whites = s.smart_whites.clone();
        let epoch = s.media.smart_folder_epoch.clone();
        let before = epoch.load(std::sync::atomic::Ordering::SeqCst);
        let busy = whites.try_publication().unwrap();
        let error = finish_session(&mut s).unwrap_err().to_string();
        assert!(error.contains("Try again"), "{error}");
        assert_eq!(epoch.load(std::sync::atomic::Ordering::SeqCst), before, "a refused finish retires nothing");
        if matches!(finish, "close" | "headless") {
            // these save before they wait for the folder: a stalled write costs no save
            assert!(s.pending_log.is_empty(), "{finish}: saved despite the busy folder");
            assert_eq!(s.catalog.photo(id).unwrap().as_shot_wb, Some((5100.0, 3.0)));
        } else {
            assert_eq!(s.pending_log.len(), pending);
            assert_eq!(s.catalog.photo(id).unwrap().as_shot_wb, Some((6500.0, 0.0)));
        }
        assert!(!other.exists());

        drop(busy);
        finish_session(&mut s).unwrap();
        assert_ne!(epoch.load(std::sync::atomic::Ordering::SeqCst), before, "late writers are refused");
        drop(s);
        std::fs::remove_file(path).unwrap();
        let reopened = open(&dir, false);
        let photo = reopened.catalog.photo(id).unwrap();
        assert_eq!(photo.as_shot_wb, Some((5100.0, 3.0)));
        assert_eq!(photo.rating, 3);
    }
}

#[test]
fn edits_survive_restart_without_close() {
    let dir = temp_dir("crash");
    let mut s = open(&dir, true);
    assert!(s.library.as_ref().unwrap().report.created);
    assert!(s.catalog.len() > 5, "seeded demo");
    let id = s.selection.active.unwrap();
    s.execute("photo.rate", &json!({"rating": 5})).unwrap();
    s.execute("photo.flag", &json!({"flag": "reject"})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.25})).unwrap();
    // a slider drag: one undo step, logged once at the end
    s.execute("develop.beginInteraction", &json!({"label": "Contrast"})).unwrap();
    for v in [5, 10, 20, 33] {
        s.execute("develop.set", &json!({"control": "light.contrast", "value": v})).unwrap();
    }
    s.execute("develop.endInteraction", &json!({})).unwrap();
    s.execute("album.create", &json!({"name": "Keepers", "addSelected": true})).unwrap();
    s.execute("preset.create", &json!({"name": "Bright"})).unwrap();
    s.execute("edit.undo", &json!({})).ok();
    s.execute("edit.redo", &json!({})).ok();
    let expect = s.catalog.to_snapshot();
    let info = s.execute("library.info", &json!({})).unwrap();
    assert!(info["logRecords"].as_u64().unwrap() >= 5, "{info}");
    drop(s); // no close: like a crash

    let s2 = open(&dir, true);
    let r = &s2.library.as_ref().unwrap().report;
    assert!(!r.created && r.replayed >= 5, "{r:?}");
    assert_eq!(s2.catalog.to_snapshot(), expect);
    let p = s2.catalog.photo(id).unwrap();
    assert_eq!((p.rating, p.develop.light.exposure, p.develop.light.contrast), (5, 1.25, 33.0));
    assert!(s2.catalog.albums().any(|a| a.name == "Keepers" && a.photos == vec![id]));
    assert!(s2.presets.iter().any(|p| p.name == "Bright" && !p.builtin));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Compaction at the threshold runs on a worker thread (issue #37): commands go on (and stay
/// durable) meanwhile, the frame loop's `persist_if_dirty` finishes it, and a crash at any time
/// keeps every command.
#[test]
fn threshold_compaction_runs_in_the_background() {
    let dir = temp_dir("bg-compact");
    let mut s = open(&dir, true);
    s.library.as_mut().unwrap().journal_mut().policy =
        lightcraft_catalog::SnapshotPolicy { max_records: 8, max_bytes: u64::MAX, snapshot_share: 0, ..Default::default() };
    let ids: Vec<_> = s.catalog.photos().map(|p| p.id).collect();
    let mut background = 0;
    for k in 0..60usize {
        s.selection = crate::Selection::single(ids[k % ids.len()]);
        s.execute("photo.rate", &json!({"rating": k % 6})).unwrap();
        if s.execute("library.info", &json!({})).unwrap()["persistence"]["snapshotRunning"].as_bool().unwrap() {
            background += 1;
        }
        if k == 30 {
            // a crash while a compaction may be in flight (once the log's thread has written what it
            // was handed: a process that crashes in LightCraft's code keeps running it)
            s.library.as_mut().unwrap().journal_mut().flush().unwrap();
            let expect = s.catalog.to_snapshot();
            let copy = temp_dir("bg-compact-crash");
            std::fs::create_dir_all(&copy).unwrap();
            for f in ["catalog.snap", "catalog.log"] {
                if dir.join(f).exists() {
                    std::fs::copy(dir.join(f), copy.join(f)).unwrap();
                }
            }
            let s2 = open(&copy, true);
            assert_eq!(s2.catalog.to_snapshot(), expect);
            let _ = std::fs::remove_dir_all(&copy);
        }
    }
    assert!(background > 0, "compactions ran in the background");
    for _ in 0..10_000 {
        s.persist_if_dirty();
        if !s.library.as_ref().unwrap().journal().snapshot_running() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let info = s.execute("library.info", &json!({})).unwrap();
    let p = &info["persistence"];
    assert!(p["snapshots"].as_u64() >= Some(2) && p["lastSnapshot"]["background"] == true, "{p}");
    // the log holds exactly the records after the snapshot
    assert_eq!(info["logRecords"].as_u64().unwrap(), info["seq"].as_u64().unwrap() - info["snapshotSeq"].as_u64().unwrap(), "{info}");
    let expect = s.catalog.to_snapshot();
    drop(s); // no close: like a crash
    let s2 = open(&dir, true);
    assert_eq!(s2.catalog.to_snapshot(), expect);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn close_writes_snapshot_and_view_state() {
    let dir = temp_dir("close");
    let mut s = open(&dir, true);
    let ids = s.visible_cloned();
    s.execute("library.select", &json!({"ids": [ids[3].0]})).unwrap();
    s.execute("photo.rate", &json!({"rating": 2})).unwrap();
    let expect = s.catalog.to_snapshot();
    s.close_library().unwrap();
    assert_eq!(std::fs::metadata(dir.join("catalog.log")).unwrap().len(), 0);
    drop(s); // one session per library (issue #99)

    let s2 = open(&dir, true);
    let r = &s2.library.as_ref().unwrap().report;
    assert_eq!(r.replayed, 0);
    assert_eq!(s2.catalog.to_snapshot(), expect);
    assert_eq!(s2.selection.active, Some(ids[3]));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Thumbnails rendered in one session are served from the disk cache in the next, without
/// loading the source; an edit changes the key.
#[test]
fn thumbnails_come_from_the_disk_cache_after_restart() {
    let dir = temp_dir("thumbs");
    let mut s = open(&dir, true);
    let ids: Vec<_> = s.visible_cloned().into_iter().take(3).collect();
    for id in &ids {
        let job = s.thumb_job(*id, 230).unwrap();
        assert_eq!(job.request.max_w, 256, "bucketed");
        let r = job.run();
        assert!(r.loaded.is_some(), "first render decodes the source");
        s.accept(&r);
        let img = r.rendered.unwrap().image;
        assert_eq!(img.width.max(img.height), 256);
    }
    drop(s);

    let mut s = open(&dir, true);
    for id in &ids {
        let r = s.thumb_job(*id, 240).unwrap().run();
        assert!(r.loaded.is_none(), "served from cache");
        let img = r.rendered.unwrap().image;
        assert_eq!(img.width.max(img.height), 256);
    }
    let info = s.execute("library.info", &json!({})).unwrap();
    assert_eq!(info["cache"]["disk"]["hits"], 3, "{info}");
    // an edit is a new key: rendered (from the source), then cached
    s.execute("library.select", &json!({"ids": [ids[0].0]})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5})).unwrap();
    let r = s.thumb_job(ids[0], 230).unwrap().run();
    assert!(r.loaded.is_some());
    // exact-size renders (loupe, before/after, exports) bypass the thumbnail cache
    assert!(s.render_job(ids[0], 230, 230, true, true).unwrap().cache.is_none());
    assert!(s.render_job(ids[0], 230, 230, false, true).unwrap().cache.is_none());
    s.execute("library.clearPreviews", &json!({})).unwrap();
    assert!(s.thumb_job(ids[1], 230).unwrap().run().loaded.is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn new_library_without_seed_is_empty_and_compacts() {
    let dir = temp_dir("empty");
    let mut s = open(&dir, false);
    assert!(s.catalog.is_empty());
    s.execute("album.create", &json!({"name": "A"})).unwrap();
    s.execute("library.compact", &json!({})).unwrap();
    let info = s.execute("library.info", &json!({})).unwrap();
    assert_eq!(info["logRecords"], 0);
    assert_eq!(info["snapshotSeq"], info["seq"]);
    // persistence timings (issue #37): the append and the compaction were measured
    let p = &info["persistence"];
    assert!(p["appends"].as_u64() >= Some(1), "{p}");
    assert!(p["snapshots"].as_u64() >= Some(1), "{p}");
    assert!(p["lastSnapshot"]["bytes"].as_u64() > Some(0), "{p}");
    assert!(p["lastSnapshot"]["totalMs"].as_f64() >= p["lastSnapshot"]["serializeMs"].as_f64(), "{p}");
    drop(s); // one session per library (issue #99)
    let s2 = open(&dir, true);
    assert_eq!(s2.catalog.len(), 0, "an existing library is never seeded");
    assert_eq!(s2.catalog.albums().count(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn profile_favorites_and_recent_survive_reopen() {
    let dir = temp_dir("profiles");
    let mut s = open(&dir, true);
    s.execute("profile.favorite", &json!({"id": "lc.bw.sepia"})).unwrap();
    s.execute("profile.favorite", &json!({"id": "lc.vivid"})).unwrap();
    s.execute("profile.favorite", &json!({"id": "lc.vivid"})).unwrap(); // toggled off again
    assert!(s.execute("profile.favorite", &json!({"id": "nope"})).is_err());
    for id in ["lc.neutral", "lc.vivid", "lc.film.cool-fade", "lc.mono", "lc.cine.teal-amber", "lc.muted.bleached", "lc.vivid"] {
        s.execute("develop.profile", &json!({"id": id})).unwrap();
    }
    let want_recent = ["lc.vivid", "lc.muted.bleached", "lc.cine.teal-amber", "lc.mono", "lc.film.cool-fade"];
    assert_eq!(s.profile_recent, want_recent, "newest first, deduplicated, at most 5");
    drop(s); // no clean close: every command persisted already
    let mut s = open(&dir, false);
    assert_eq!(s.profile_favorites, ["lc.bw.sepia"]);
    assert_eq!(s.profile_recent, want_recent);
    let menu = s.execute("profiles.menu", &json!({})).unwrap();
    assert_eq!(menu["favorites"][0]["name"], "Sepia Tone");
    assert_eq!(menu["recent"].as_array().unwrap().len(), 5);
    assert_eq!(menu["groups"][0]["name"], "Basic");
    let list = s.execute("profiles.list", &json!({})).unwrap();
    assert!(list.as_array().unwrap().iter().any(|p| p["id"] == "lc.bw.sepia" && p["favorite"] == true));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_shown_library_folder_survives_reopen() {
    let dir = temp_dir("libfolder");
    let mut s = open(&dir, true);
    let id = s.catalog.alloc_photo_id();
    let p = lightcraft_catalog::Photo::new(
        id,
        lightcraft_catalog::Source::File { path: "/pics/trip/a.jpg".into() },
        "a.jpg",
        "JPEG",
        60,
        40,
        "2026-01-01T10:00:00",
    );
    s.commit("Add", lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
    s.execute("library.source", &json!({"kind": "libraryFolder", "path": "/pics/trip"})).unwrap();
    s.save_view();
    drop(s);
    let s = open(&dir, false);
    assert_eq!((s.source, s.library_folder.as_deref()), (crate::LibrarySource::LibraryFolder, Some("/pics/trip")));
    drop(s);
    // a folder that holds none of the library's photos any more opens on everything too
    std::fs::write(dir.join("view.json"), br#"{"source": {"kind": "libraryFolder"}, "library_folder": "/no/such/folder"}"#).unwrap();
    let s = open(&dir, false);
    assert_eq!((s.source, s.library_folder.clone()), (crate::LibrarySource::All, None));
    drop(s);
    // a view file that names the source but no folder opens on everything, never an empty grid
    std::fs::write(dir.join("view.json"), br#"{"source": {"kind": "libraryFolder"}}"#).unwrap();
    let s = open(&dir, false);
    assert_eq!((s.source, s.library_folder), (crate::LibrarySource::All, None));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A folder made in LightCraft is listed while empty, so it reopens as the folder shown.
#[test]
fn a_shown_empty_made_folder_survives_reopen() {
    let root = crate::tests::TestDir::new("made-reopen");
    let dir = root.join("library");
    let mut s = open(&dir, false);
    let made = s.execute("folder.create", &json!({"parent": root.to_string_lossy(), "name": "new"})).unwrap();
    let path = made["path"].as_str().unwrap();
    s.execute("library.source", &json!({"kind": "libraryFolder", "path": path})).unwrap();
    s.save_view();
    drop(s);
    let s = open(&dir, false);
    assert_eq!((s.source, s.library_folder.as_deref()), (crate::LibrarySource::LibraryFolder, Some(path)));
}

/// Smart albums with a rule set: all / any / none, nested groups, validation, live updates.
#[test]
fn smart_album_rule_sets() {
    let mut s = crate::Session::with_demo();
    s.clock = Box::new(|| "2026-10-02T12:00:00".to_string());
    let fields = s.execute("album.ruleFields", &serde_json::json!({})).unwrap();
    assert!(fields.as_array().unwrap().iter().any(|f| f["field"] == "keywords" && f["ops"].as_array().unwrap().len() > 3));
    // each field names its field-menu group (null at the top level)
    let group = |id: &str| fields.as_array().unwrap().iter().find(|f| f["field"] == id).map(|f| f["group"].clone());
    assert_eq!(group("filePath"), Some(serde_json::json!("File")));
    assert_eq!(group("rating"), Some(serde_json::Value::Null));
    // choices stay the ids rules store; choiceLabels maps them to what people read
    let flag = fields.as_array().unwrap().iter().find(|f| f["field"] == "copyrightStatus").unwrap();
    assert_eq!(flag["choices"], serde_json::json!(["copyrighted", "publicDomain", "unknown"]));
    assert_eq!(flag["choiceLabels"]["publicDomain"], "Public Domain");
    let album = fields.as_array().unwrap().iter().find(|f| f["field"] == "album").unwrap();
    assert_eq!((album["kind"].as_str(), album["ops"].as_array().map(Vec::len)), (Some("album"), Some(2)), "an album id, is / isn't");
    let bad = s.execute(
        "album.createSmart",
        &serde_json::json!({"name": "Bad", "rules": {"ruleSet": {"rules": [{"field": "rating", "op": "contains", "value": 1}]}}}),
    );
    assert!(bad.is_err(), "operators are checked");
    // yes/no values: "false" means no, anything unreadable is an error rather than a silent yes
    let maybe = s.execute(
        "album.createSmart",
        &serde_json::json!({"name": "Maybe", "rules": {"ruleSet": {"rules": [{"field": "edited", "op": "is", "value": "maybe"}]}}}),
    );
    assert!(maybe.is_err_and(|e| e.to_string().contains("yes or no")), "unreadable yes/no value");
    // the library filter checks a rule set the same way, instead of quietly showing nothing
    for rules in [serde_json::json!([{"field": "edited", "op": "is", "value": "maybe"}]), serde_json::json!([{"field": "nope", "op": "is"}])] {
        let r = s.execute("library.filter", &serde_json::json!({"ruleSet": {"rules": rules}}));
        assert!(r.is_err(), "{rules}");
    }
    assert!(s.filter.rule_set.is_none(), "a refused filter isn't applied");
    s.execute("library.filter", &serde_json::json!({"ruleSet": {"rules": [{"field": "edited", "op": "is", "value": "no"}]}})).unwrap();
    s.execute("library.filter", &serde_json::json!({"ruleSet": null})).unwrap();
    let r = s
        .execute(
            "album.createSmart",
            &serde_json::json!({"name": "Unedited", "rules": {"ruleSet": {"rules": [{"field": "edited", "op": "is", "value": "false"}]}}}),
        )
        .unwrap();
    let unedited = s.catalog.photos().filter(|p| !p.deleted && !p.is_edited()).count();
    assert_eq!(r["count"].as_u64(), Some(unedited as u64));
    let r = s
        .execute(
            "album.createSmart",
            &serde_json::json!({"name": "Good ones", "rules": {"ruleSet": {"match": "all", "rules": [
                {"field": "rating", "op": "gte", "value": 4},
                {"group": {"match": "none", "rules": [{"field": "flag", "op": "is", "value": "reject"}]}}
            ]}}}),
        )
        .unwrap();
    let id = lightcraft_catalog::AlbumId(r["id"].as_u64().unwrap());
    let want = s.catalog.photos().filter(|p| !p.deleted && p.rating >= 4 && p.flag != lightcraft_catalog::Flag::Reject).count();
    assert!(want > 0);
    assert_eq!(s.catalog.album_count(id), want);
    // live: a new 5-star photo joins
    let other = s.catalog.photos().find(|p| p.rating < 4 && !p.deleted).unwrap().id;
    s.execute("photo.rate", &serde_json::json!({"ids": [other.0], "rating": 5})).unwrap();
    assert_eq!(s.catalog.album_count(id), want + 1);
    // the same rules work as a library filter (agents: library.filter {ruleSet})
    s.execute("library.filter", &serde_json::json!({"ruleSet": {"rules": [{"field": "rating", "op": "is", "value": 5}]}})).unwrap();
    assert!(s.visible_cloned().iter().all(|id| s.catalog.photo(*id).unwrap().rating == 5));
    let list = s.execute("albums.list", &serde_json::json!({})).unwrap();
    let a = list.as_array().unwrap().iter().find(|a| a["name"] == "Good ones").unwrap().clone();
    assert!(a.to_string().contains("rating is ≥ 4"), "{a}");
}

/// `label` and `labels` set together (only through `library.filter`, or a filter saved with the
/// single label) AND, and the chip says what they let through, not their union.
#[test]
fn filter_label_and_labels_together_chip() {
    use lightcraft_catalog::ColorLabel;
    let mut s = crate::Session::with_demo();
    let ids: Vec<u64> = s.catalog.photos().take(3).map(|p| p.id.0).collect();
    for (id, l) in ids.iter().zip(["red", "yellow", "green"]) {
        s.execute("photo.label", &json!({"ids": [id], "label": l})).unwrap();
    }
    let reds = s.catalog.photos().filter(|p| p.in_library() && p.label == Some(ColorLabel::Red)).count();
    let chip = |s: &Session| crate::filter_chips(&s.filter, &s.catalog).into_iter().find(|c| c.label.starts_with("Label")).expect("a label chip");
    s.execute("library.filter", &json!({"label": "red", "labels": ["yellow", "red"]})).unwrap();
    assert_eq!(s.visible_cloned().len(), reds);
    assert_eq!(chip(&s).label, "Label: Red");
    // nothing passes both: the chip names both constraints
    s.execute("library.filter", &json!({"label": "red", "labels": ["yellow", "green"]})).unwrap();
    assert_eq!(s.visible_cloned().len(), 0);
    assert_eq!(chip(&s).label, "Label: Red and (Yellow or Green)");
    s.execute("library.filter", &chip(&s).clear).unwrap();
    assert_eq!((s.filter.label, s.filter.labels.len()), (None, 0));
}

/// The filter bar's label multi-select: any of the chosen labels.
#[test]
fn filter_any_of_several_labels() {
    use lightcraft_catalog::ColorLabel;
    let mut s = crate::Session::with_demo();
    let ids: Vec<u64> = s.catalog.photos().take(3).map(|p| p.id.0).collect();
    for (id, l) in ids.iter().zip(["red", "yellow", "green"]) {
        s.execute("photo.label", &serde_json::json!({"ids": [id], "label": l})).unwrap();
    }
    s.execute("library.filter", &serde_json::json!({"labels": ["red", "yellow"]})).unwrap();
    let vis = s.visible_cloned();
    let want = s.catalog.photos().filter(|p| p.in_library() && matches!(p.label, Some(ColorLabel::Red | ColorLabel::Yellow))).count();
    assert_eq!(want, 2);
    assert_eq!(vis.len(), want);
    assert!(vis.iter().all(|id| matches!(s.catalog.photo(*id).unwrap().label, Some(ColorLabel::Red | ColorLabel::Yellow))));
    assert!(s.filter.describe().contains("label red or yellow"));
    s.execute("library.filter", &serde_json::json!({"labels": []})).unwrap();
    assert!(s.visible_cloned().len() > want);
}

/// The filter bar's flag multi-select (#2588): Picked and Unflagged together hide only the rejects,
/// as Lightroom Classic's flag toggles do; one chip clears both, and the old single `flag` still filters.
#[test]
fn filter_any_of_several_flags() {
    use lightcraft_catalog::Flag;
    let mut s = crate::Session::with_demo();
    let ids: Vec<u64> = s.catalog.photos().take(4).map(|p| p.id.0).collect();
    for (id, f) in ids.iter().zip(["pick", "pick", "reject", "none"]) {
        s.execute("photo.flag", &json!({"ids": [id], "flag": f})).unwrap();
    }
    let count = |s: &Session, want: &[Flag]| s.catalog.photos().filter(|p| p.in_library() && want.contains(&p.flag)).count();
    let (picks, rejects, all) = (count(&s, &[Flag::Pick]), count(&s, &[Flag::Reject]), count(&s, &[Flag::Pick, Flag::Reject, Flag::None]));
    assert!(picks >= 2 && rejects >= 1 && all > picks + rejects, "picks {picks}, rejects {rejects}, all {all}");
    s.execute("library.filter", &json!({"flags": ["pick", "none"]})).unwrap();
    let vis = s.visible_cloned();
    assert_eq!(vis.len(), all - rejects);
    assert!(vis.iter().all(|id| s.catalog.photo(*id).unwrap().flag != Flag::Reject));
    assert!(s.filter.describe().contains("flag pick or none"), "{}", s.filter.describe());
    let chips = crate::filter_chips(&s.filter, &s.catalog);
    let chip = chips.iter().find(|c| c.label.starts_with("Flag")).expect("a flag chip");
    assert_eq!(chip.label, "Flag: pick or none");
    s.execute("library.filter", &chip.clear).unwrap();
    assert_eq!(s.visible_cloned().len(), all);
    // `null` clears the list, as it clears the single flag
    s.execute("library.filter", &json!({"flags": ["reject"]})).unwrap();
    assert_eq!(s.visible_cloned().len(), rejects);
    s.execute("library.filter", &json!({"flags": null})).unwrap();
    assert!(s.filter.flags.is_empty());
    assert_eq!(s.visible_cloned().len(), all);
    // the single flag of saved filters and agents filters as before
    s.execute("library.filter", &json!({"flag": "pick"})).unwrap();
    assert_eq!(s.visible_cloned().len(), picks);
}

/// `flag` and `flags` set together (only through `library.filter`) AND, and the chip says what
/// they let through, not their union.
#[test]
fn filter_flag_and_flags_together_chip() {
    use lightcraft_catalog::Flag;
    let mut s = crate::Session::with_demo();
    let ids: Vec<u64> = s.catalog.photos().take(3).map(|p| p.id.0).collect();
    for (id, f) in ids.iter().zip(["pick", "reject", "none"]) {
        s.execute("photo.flag", &json!({"ids": [id], "flag": f})).unwrap();
    }
    let picks = s.catalog.photos().filter(|p| p.in_library() && p.flag == Flag::Pick).count();
    let chip = |s: &Session| crate::filter_chips(&s.filter, &s.catalog).into_iter().find(|c| c.label.starts_with("Flag")).expect("a flag chip").label;
    s.execute("library.filter", &json!({"flag": "pick", "flags": ["pick", "none"]})).unwrap();
    assert_eq!(s.visible_cloned().len(), picks);
    assert_eq!(chip(&s), "Flag: pick");
    // nothing passes both: the chip names both constraints
    s.execute("library.filter", &json!({"flag": "pick", "flags": ["reject", "none"]})).unwrap();
    assert_eq!(s.visible_cloned().len(), 0);
    assert_eq!(chip(&s), "Flag: pick and (reject or none)");
}

/// Quick Collection / target album: B toggles the selection in it (created on first use);
/// another album can be the target; clear empties it; all undoable.
#[test]
fn quick_collection_and_target_album() {
    let mut s = crate::Session::with_demo();
    let ids: Vec<u64> = s.catalog.photos().take(3).map(|p| p.id.0).collect();
    assert!(s.catalog.quick_collection().is_none());
    s.execute("library.select", &serde_json::json!({"ids": [ids[0], ids[1]]})).unwrap();
    let r = s.execute("album.toggleTarget", &serde_json::json!({})).unwrap();
    assert_eq!((r["added"].as_bool(), r["count"].as_u64(), r["name"].as_str()), (Some(true), Some(2), Some("Quick Collection")));
    let quick = s.catalog.quick_collection().expect("created");
    // again: both are in it, so they come out
    assert_eq!(s.execute("album.toggleTarget", &serde_json::json!({})).unwrap()["count"], 0);
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(s.catalog.album_count(quick), 2);
    // a regular album as the target
    let alb = s.execute("album.create", &serde_json::json!({"name": "Picks"})).unwrap()["id"].as_u64().unwrap();
    s.execute("album.setTarget", &serde_json::json!({"id": alb})).unwrap();
    s.execute("album.toggleTarget", &serde_json::json!({"ids": [ids[2]]})).unwrap();
    assert_eq!(s.catalog.album_count(lightcraft_catalog::AlbumId(alb)), 1);
    assert_eq!(s.catalog.album_count(quick), 2, "the Quick Collection is untouched");
    let smart = s.execute("album.createSmart", &serde_json::json!({"name": "S", "rules": {"rating": 3}})).unwrap()["id"].as_u64().unwrap();
    assert!(s.execute("album.setTarget", &serde_json::json!({"id": smart})).is_err());
    s.execute("album.setTarget", &serde_json::json!({"id": null})).unwrap();
    s.execute("album.clearQuick", &serde_json::json!({})).unwrap();
    assert_eq!(s.catalog.album_count(quick), 0);
}

/// Scaling check (ignored: `cargo test --release -p lightcraft-engine -- --ignored scale --nocapture`):
/// the per-frame / per-click library queries on a 100k-photo catalog.
#[test]
#[ignore]
fn scale_100k_library_queries() {
    use lightcraft_catalog::{Op, Photo, PhotoId, Source};
    use std::time::Instant;
    let mut s = crate::Session::new();
    let n = 100_000u64;
    let mut ops = Vec::with_capacity(n as usize);
    for i in 0..n {
        let mut p = Photo::new(
            PhotoId(i + 1),
            Source::Demo { scene: (i % 20) as u32 },
            &format!("IMG_{i:06}.jpg"),
            "JPEG",
            6000,
            4000,
            "2026-01-01T00:00:00",
        );
        p.captured = Some(format!("20{:02}-{:02}-{:02}T{:02}:00:00", 10 + i % 16, 1 + i % 12, 1 + i % 28, i % 24));
        p.rating = (i % 6) as u8;
        p.meta.keywords = vec![format!("kw{}", i % 500), "travel|italy".into()];
        p.meta.camera = format!("Model {}", i % 30);
        ops.push(Op::AddPhoto { photo: Box::new(p) });
    }
    let t = Instant::now();
    s.commit("Add", Op::Batch { ops }).unwrap();
    eprintln!("add 100k: {:.0} ms", t.elapsed().as_secs_f64() * 1e3);
    let time = |what: &str, f: &mut dyn FnMut()| {
        let t = Instant::now();
        f();
        let ms = t.elapsed().as_secs_f64() * 1e3;
        eprintln!("{what}: {ms:.1} ms");
        ms
    };
    let mut worst: Vec<(String, f64)> = Vec::new();
    let mut m = |w: &str, f: &mut dyn FnMut()| worst.push((w.to_string(), time(w, f)));
    m("visible (all)", &mut || {
        let _ = s.visible_cloned();
    });
    m("visible (cached)", &mut || {
        let _ = s.visible_cloned();
    });
    m("filter rating ≥ 4", &mut || {
        s.execute("library.filter", &serde_json::json!({"rating": 4})).unwrap();
        let _ = s.visible_cloned();
    });
    m("filter ruleSet keyword + date", &mut || {
        s.execute("library.filter", &serde_json::json!({"rating": 0, "ruleSet": {"rules": [{"field": "keywords", "op": "contains", "value": "kw42"}, {"field": "captureDate", "op": "is", "value": "2015"}]}})).unwrap();
        let _ = s.visible_cloned();
    });
    s.execute("library.filter", &serde_json::json!({"ruleSet": null})).unwrap();
    m("date groups", &mut || {
        let _ = s.execute("library.groups", &serde_json::json!({})).unwrap();
    });
    m("keyword tree", &mut || {
        let _ = s.execute("keyword.list", &serde_json::json!({})).unwrap();
    });
    m("keyword suggestions", &mut || {
        let _ = s.catalog.keyword_suggestions(&["kw1".to_string()], "kw", 12);
    });
    let alb = s.execute("album.createSmart", &serde_json::json!({"name": "S", "rules": {"rating": 5}})).unwrap()["id"].as_u64().unwrap();
    m("smart album count", &mut || {
        let _ = s.catalog.album_count(lightcraft_catalog::AlbumId(alb));
    });
    m("albums.list", &mut || {
        let _ = s.execute("albums.list", &serde_json::json!({})).unwrap();
    });
    m("select all", &mut || {
        s.execute("library.selectAll", &serde_json::json!({})).unwrap();
    });
    m("rate 100k selected", &mut || {
        s.execute("photo.rate", &serde_json::json!({"rating": 3})).unwrap();
    });
    m("undo", &mut || {
        s.execute("edit.undo", &serde_json::json!({})).unwrap();
    });
    // a 20k-photo album sorted by capture date (no filter)
    let big = s.execute("album.create", &serde_json::json!({"name": "Big"})).unwrap()["id"].as_u64().unwrap();
    let ids: Vec<u64> = (0..n).rev().step_by(5).map(|i| i + 1).collect();
    m("add 20k to an album", &mut || {
        s.execute("album.addPhotos", &serde_json::json!({"id": big, "ids": ids})).unwrap();
    });
    m("album of 20k (capture-date sort)", &mut || {
        s.execute("library.source", &serde_json::json!({"kind": "album", "id": big})).unwrap();
        let _ = s.visible_cloned();
    });
    s.execute("library.source", &serde_json::json!({"kind": "all"})).unwrap();
    let half: Vec<u64> = ids.iter().copied().step_by(2).collect();
    m("remove 10k from the album", &mut || {
        s.execute("album.removePhotos", &serde_json::json!({"id": big, "ids": half})).unwrap();
    });
    worst.sort_by(|a, b| b.1.total_cmp(&a.1));
    eprintln!("slowest: {:?}", &worst[..3]);
}

/// Issue #99: a library is open in one session at a time. A second opener is refused (nothing
/// read or written), the owning session can reopen it, and it is free again once closed.
#[test]
fn a_library_open_elsewhere_is_refused() {
    let dir = temp_dir("locked");
    let mut s = open(&dir, true);
    s.execute("photo.rate", &json!({"rating": 3})).unwrap();
    // (written by the log's own thread)
    s.library.as_mut().unwrap().journal_mut().flush().unwrap();
    let log = std::fs::read(dir.join("catalog.log")).unwrap();

    let mut other = Session::new();
    let e = other.open_library(&dir, true).unwrap_err();
    assert!(matches!(e, crate::EngineError::LibraryInUse(_)), "{e:?}");
    assert!(e.to_string().contains("already open in"), "{e}");
    assert!(other.library.is_none());
    assert_eq!(std::fs::read(dir.join("catalog.log")).unwrap(), log, "the refused opener wrote nothing");

    // the session that has it open may reopen it (Settings → Open Library on the same folder)
    s.close_library().unwrap();
    s.open_library(&dir, true).unwrap();
    assert!(other.open_library(&dir, true).is_err(), "still locked after reopening");
    s.execute("photo.rate", &json!({"rating": 4})).unwrap();
    let expect = s.catalog.to_snapshot();

    drop(s);
    other.open_library(&dir, true).unwrap();
    assert_eq!(other.catalog.to_snapshot(), expect);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A capture-time shift from an agent can't overflow or write a date no one can read back: a
/// shift of more than 10,000 years is refused and nothing changes; an ordinary one still works.
#[test]
fn capture_time_shift_is_bounded() {
    let mut s = crate::Session::with_demo();
    let id = s.catalog.photos().next().unwrap().id;
    let before = s.catalog.photo(id).unwrap().captured.clone();
    for p in [
        serde_json::json!({"ids": [id.0], "shift": 1e30}),
        serde_json::json!({"ids": [id.0], "hours": -1e15}),
        serde_json::json!({"ids": [id.0], "shift": 9.3e18}),
    ] {
        let r = s.execute("photo.setCaptureTime", &p);
        // a real refusal, not the panic guard catching an overflow ("failed unexpectedly")
        assert!(r.as_ref().is_err_and(|e| e.to_string().contains("10,000 years")), "{p}: {r:?}");
        assert_eq!(s.catalog.photo(id).unwrap().captured, before, "{p} changed nothing");
    }
    s.execute("photo.setCaptureTime", &serde_json::json!({"ids": [id.0], "hours": 1})).unwrap();
    assert_ne!(s.catalog.photo(id).unwrap().captured, before);
    // a shift that would take a photo past year 9999 says so, rather than skipping it quietly
    s.execute("photo.setCaptureTime", &serde_json::json!({"ids": [id.0], "time": "9999-12-31T12:00:00"})).unwrap();
    let r = s.execute("photo.setCaptureTime", &serde_json::json!({"ids": [id.0], "hours": 24}));
    assert!(r.as_ref().is_err_and(|e| e.to_string().contains("9999")), "{r:?}");
    assert_eq!(s.catalog.photo(id).unwrap().captured.as_deref(), Some("9999-12-31T12:00:00"), "unchanged");
}

/// A capture time that doesn't fully read (a Lightroom catalog's `captureTime` is copied
/// verbatim) is left as it is and counted, not shifted into a clean-looking wrong time, and it
/// isn't mistaken for one that would leave years 0000–9999.
#[test]
fn capture_time_shift_counts_photos_whose_time_does_not_read() {
    let mut s = crate::Session::with_demo();
    let ids: Vec<_> = s.catalog.photos().take(2).map(|p| p.id).collect();
    let (good, bad) = (ids[0], ids[1]);
    for (id, t) in [(good, "2026-01-01T10:00:00"), (bad, "2026-01-01T10:00:00 and more")] {
        s.catalog.apply(lightcraft_catalog::Op::SetCaptured { id, captured: Some(t.into()) }).unwrap();
    }
    let r = s.execute("photo.setCaptureTime", &serde_json::json!({"ids": [good.0, bad.0], "hours": 1})).unwrap();
    assert_eq!(r["unreadable"], 1, "the unreadable photo is counted: {r}");
    assert_eq!(r["changed"], 1, "{r}");
    let captured = |s: &crate::Session, id| s.catalog.photo(id).unwrap().captured.clone();
    assert_eq!(captured(&s, good).as_deref(), Some("2026-01-01T11:00:00"));
    assert_eq!(captured(&s, bad).as_deref(), Some("2026-01-01T10:00:00 and more"), "left as it was");
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(captured(&s, good).as_deref(), Some("2026-01-01T10:00:00"), "one undo step");
    // a shift past year 9999 for the readable photo is still the out-of-range refusal, and the
    // unreadable one alone isn't
    let r = s.execute("photo.setCaptureTime", &serde_json::json!({"ids": [bad.0], "hours": 24 * 365 * 9000})).unwrap();
    assert_eq!((r["changed"].as_u64(), r["unreadable"].as_u64()), (Some(0), Some(1)), "{r}");
    let r = s.execute("photo.setCaptureTime", &serde_json::json!({"ids": [good.0, bad.0], "hours": 24 * 365 * 9000}));
    assert!(r.as_ref().is_err_and(|e| e.to_string().contains("1 photo(s) outside")), "{r:?}");
}

/// Setting the active photo's time moves the others by its change, so an active photo whose own
/// time doesn't read can't anchor it: refused, nothing changes. Alone, or setting every photo's
/// time, it gets the time, which repairs it.
#[test]
fn capture_time_set_refuses_an_active_photo_whose_time_does_not_read() {
    let mut s = crate::Session::with_demo();
    let ids: Vec<_> = s.catalog.photos().take(2).map(|p| p.id).collect();
    let (bad, other) = (ids[0], ids[1]);
    let broken = "2026-01-01T10:00:00 and more";
    for (id, t) in [(bad, broken), (other, "2026-01-01T12:00:00")] {
        s.catalog.apply(lightcraft_catalog::Op::SetCaptured { id, captured: Some(t.into()) }).unwrap();
    }
    s.execute("library.select", &serde_json::json!({"ids": [bad.0, other.0], "active": bad.0})).unwrap();
    assert_eq!(s.active(), Some(bad));
    let captured = |s: &crate::Session, id| s.catalog.photo(id).unwrap().captured.clone();
    let r = s.execute("photo.setCaptureTime", &serde_json::json!({"ids": [bad.0, other.0], "time": "2026-01-01T11:00:00"}));
    assert!(r.as_ref().is_err_and(|e| e.to_string().contains("can't be read")), "{r:?}");
    assert_eq!(captured(&s, bad).as_deref(), Some(broken), "refused: unchanged");
    assert_eq!(captured(&s, other).as_deref(), Some("2026-01-01T12:00:00"), "refused: the others don't move");
    let r = s.execute("photo.setCaptureTime", &serde_json::json!({"ids": [bad.0], "time": "2026-01-01T11:00:00"})).unwrap();
    assert_eq!((r["changed"].as_u64(), r["unreadable"].as_u64()), (Some(1), Some(0)), "{r}");
    assert_eq!(captured(&s, bad).as_deref(), Some("2026-01-01T11:00:00"), "alone, it gets the time");
    s.catalog.apply(lightcraft_catalog::Op::SetCaptured { id: bad, captured: Some(broken.into()) }).unwrap();
    let r = s.execute("photo.setCaptureTime", &serde_json::json!({"ids": [bad.0, other.0], "time": "2026-01-01T11:00:00", "each": true})).unwrap();
    assert_eq!((r["changed"].as_u64(), r["unreadable"].as_u64()), (Some(2), Some(0)), "{r}");
    assert_eq!(captured(&s, bad).as_deref(), Some("2026-01-01T11:00:00"), "each repairs it");
}

/// Values are checked too: an agent's rule set with a date that isn't one, or a rating of 9, is
/// refused with the rule's position, by album.createSmart and library.filter alike.
#[test]
fn smart_rule_values_are_checked_by_commands() {
    let mut s = crate::Session::with_demo();
    let r = s.execute(
        "album.createSmart",
        &serde_json::json!({"name": "Odd", "rules": {"ruleSet": {"rules": [
            {"field": "rating", "op": "gte", "value": 3},
            {"field": "captureDate", "op": "is", "value": "banana"}
        ]}}}),
    );
    let e = r.expect_err("a date that isn't one").to_string();
    assert!(e.contains("rule 2:") && e.contains("needs a date"), "{e}");
    assert!(s.catalog.albums().all(|a| a.name != "Odd"));
    let e = s
        .execute("library.filter", &serde_json::json!({"ruleSet": {"rules": [{"field": "rating", "op": "gte", "value": 9}]}}))
        .expect_err("rating 9")
        .to_string();
    assert!(e.contains("rule 1: no rating 0–5 is ≥ 9"), "{e}");
}

/// A smart album saved with an old album operator (≥, from when Album was a number field) can
/// still be edited: its rule is read as the "isn't" it always meant.
#[test]
fn old_album_operator_rules_stay_editable() {
    use lightcraft_catalog::{Album, AlbumId, Op};
    let mut s = crate::Session::with_demo();
    let trip = s.execute("album.create", &serde_json::json!({"name": "Trip", "addSelected": false})).unwrap()["id"].as_u64().unwrap();
    let rules: lightcraft_catalog::Filter =
        serde_json::from_value(serde_json::json!({"ruleSet": {"rules": [{"field": "album", "op": "gte", "value": trip}]}})).unwrap();
    let id = s.catalog.alloc_album_id();
    s.catalog.apply(Op::AddAlbum { album: Album { smart: Some(Box::new(rules)), ..Album::new(id, "Old") } }).unwrap();
    s.execute("album.setRules", &serde_json::json!({"id": id.0, "rules": {"rating": 2}})).unwrap();
    let saved = serde_json::to_string(&s.catalog.album(AlbumId(id.0)).unwrap().smart).unwrap();
    assert!(saved.contains(r#""op":"isNot""#), "{saved}");
    s.execute("library.filter", &serde_json::json!({"ruleSet": {"rules": [{"field": "album", "op": "lte", "value": trip}]}})).unwrap();
}

/// Renaming and changing the rules is one step: both or neither, undone together.
#[test]
fn set_rules_with_a_name_is_one_step() {
    let mut s = crate::Session::with_demo();
    let id = s.execute("album.createSmart", &serde_json::json!({"name": "Old", "rules": {"rating": 3}})).unwrap()["id"].as_u64().unwrap();
    let album = |s: &crate::Session| s.catalog.album(lightcraft_catalog::AlbumId(id)).unwrap().clone();
    let good = serde_json::json!({"ruleSet": {"rules": [{"field": "rating", "op": "gte", "value": 4}]}});
    let bad = serde_json::json!({"ruleSet": {"rules": [{"field": "captureDate", "op": "is", "value": "banana"}]}});
    // refused rules: the name stays too
    assert!(s.execute("album.setRules", &serde_json::json!({"id": id, "name": "New", "replace": true, "rules": bad})).is_err());
    assert_eq!(album(&s).name, "Old");
    let undo = s.undo.len();
    s.execute("album.setRules", &serde_json::json!({"id": id, "name": "New", "replace": true, "rules": good})).unwrap();
    assert_eq!((album(&s).name.as_str(), s.undo.len()), ("New", undo + 1), "one undo step");
    assert!(album(&s).smart.unwrap().rule_set.is_some());
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(album(&s).name, "Old");
    assert!(album(&s).smart.unwrap().rule_set.is_none(), "undone together");
    // a blank name keeps the album's
    s.execute("album.setRules", &serde_json::json!({"id": id, "name": "  ", "rules": {"rating": 5}})).unwrap();
    assert_eq!(album(&s).name, "Old");
}

/// The rules dialog sends `replace` and has no album field: a view of an album saved as a smart
/// album stays limited to that album after OK, until a call says `album: null`.
#[test]
fn editing_a_smart_album_made_from_an_album_view_keeps_the_album() {
    use lightcraft_catalog::AlbumId;
    let mut s = crate::Session::with_demo();
    let trip = s.execute("album.create", &serde_json::json!({"name": "Trip", "addSelected": false})).unwrap()["id"].as_u64().unwrap();
    let all = s.catalog.photos().map(|p| p.id.0).collect::<Vec<_>>();
    s.execute("album.addPhotos", &serde_json::json!({"id": trip, "ids": [all[0], all[1]]})).unwrap();
    s.execute("library.source", &serde_json::json!({"kind": "album", "id": trip})).unwrap();
    let id = s.execute("album.createSmart", &serde_json::json!({"name": "From Trip"})).unwrap()["id"].as_u64().unwrap();
    let album_of = |s: &crate::Session| s.catalog.album(AlbumId(id)).unwrap().smart.as_ref().unwrap().album;
    let r = s.execute("album.setRules", &serde_json::json!({"id": id, "replace": true, "rules": {"ruleSet": {"rules": []}}})).unwrap();
    assert_eq!((album_of(&s), r["count"].as_u64()), (Some(AlbumId(trip)), Some(2)), "still limited to the album: {r}");
    let r = s.execute("album.setRules", &serde_json::json!({"id": id, "replace": true, "rules": {"album": null}})).unwrap();
    assert_eq!(album_of(&s), None, "and dropped on purpose: {r}");
}

/// albums.list says which smart albums have rules that no longer check, and why.
#[test]
fn album_list_reports_problems() {
    let mut s = crate::Session::with_demo();
    let trip = s.execute("album.create", &serde_json::json!({"name": "Trip", "addSelected": false})).unwrap()["id"].as_u64().unwrap();
    let rules = serde_json::json!({"ruleSet": {"rules": [{"field": "album", "op": "is", "value": trip}]}});
    let id = s.execute("album.createSmart", &serde_json::json!({"name": "In Trip", "rules": rules})).unwrap()["id"].as_u64().unwrap();
    let find = |s: &mut crate::Session| {
        let list = s.execute("albums.list", &serde_json::json!({})).unwrap();
        list.as_array().unwrap().iter().find(|a| a["id"] == id).cloned().unwrap()
    };
    assert_eq!(find(&mut s)["problems"], serde_json::json!([]));
    s.execute("album.delete", &serde_json::json!({"id": trip})).unwrap();
    assert_eq!(find(&mut s)["problems"], serde_json::json!([format!("rule 1: no album {trip}")]));
}

/// "Travel" = keywords contain travel, but not in "Excluded Photos" (red or rejected): the counts
/// follow, and Excluded Photos can't then test Travel back (a loop).
#[test]
fn smart_album_excluding_a_smart_album() {
    let mut s = crate::Session::with_demo();
    let excluded = s
        .execute(
            "album.createSmart",
            &serde_json::json!({"name": "Excluded Photos", "rules": {"ruleSet": {"match": "any", "rules": [
                {"field": "label", "op": "is", "value": "red"}, {"field": "flag", "op": "is", "value": "reject"}]}}}),
        )
        .unwrap()["id"]
        .as_u64()
        .unwrap();
    let keyword = s.catalog.photos().flat_map(|p| p.meta.keywords.clone()).next().expect("a demo keyword");
    let travel = s
        .execute(
            "album.createSmart",
            &serde_json::json!({"name": "Travel", "rules": {"ruleSet": {"rules": [
                {"field": "keywords", "op": "contains", "value": keyword}, {"field": "album", "op": "isNot", "value": excluded}]}}}),
        )
        .unwrap()["id"]
        .as_u64()
        .unwrap();
    let count = |s: &crate::Session| s.catalog.album_count(lightcraft_catalog::AlbumId(travel));
    let want = |s: &crate::Session| {
        s.catalog
            .photos()
            .filter(|p| !p.deleted && p.meta.keywords.iter().any(|k| k.to_lowercase().contains(&keyword.to_lowercase())))
            .filter(|p| p.label != Some(lightcraft_catalog::ColorLabel::Red) && p.flag != lightcraft_catalog::Flag::Reject)
            .count()
    };
    assert_eq!(count(&s), want(&s));
    // reject one of Travel's photos: it leaves Travel
    let before = count(&s);
    let id = s.catalog.photos().find(|p| s.catalog.album_contains(lightcraft_catalog::AlbumId(travel), p)).map(|p| p.id).expect("a travel photo");
    s.execute("photo.flag", &serde_json::json!({"ids": [id.0], "flag": "reject"})).unwrap();
    assert_eq!(count(&s), before - 1);
    // Excluded Photos testing Travel back would include itself
    let looped = s.execute(
        "album.setRules",
        &serde_json::json!({"id": excluded, "rules": {"ruleSet": {"rules": [{"field": "album", "op": "is", "value": travel}]}}, "replace": true}),
    );
    assert!(looped.is_err_and(|e| e.to_string().contains("would make this album include itself")), "a loop is refused");
    // agents read the album by name in the summary
    let list = s.execute("albums.list", &serde_json::json!({})).unwrap();
    let travel_json = list.as_array().unwrap().iter().find(|a| a["id"] == travel).cloned().unwrap();
    assert!(travel_json["rulesText"].as_str().unwrap_or("").contains("album isn't “Excluded Photos”"), "{travel_json}");
}

/// "Update Rules from Current Filter" refuses a loop too: showing A ("Album isn't B") and
/// updating B from that view would make B test itself.
#[test]
fn rules_from_the_view_cant_loop() {
    let mut s = crate::Session::with_demo();
    let b = s.execute("album.createSmart", &serde_json::json!({"name": "B", "rules": {"rating": 2}})).unwrap()["id"].as_u64().unwrap();
    let rules = serde_json::json!({"ruleSet": {"rules": [{"field": "album", "op": "isNot", "value": b}]}});
    let a = s.execute("album.createSmart", &serde_json::json!({"name": "A", "rules": rules})).unwrap()["id"].as_u64().unwrap();
    s.execute("library.source", &serde_json::json!({"kind": "album", "id": a})).unwrap();
    let before = s.catalog.album(lightcraft_catalog::AlbumId(b)).unwrap().smart.clone();
    let r = s.execute("album.setRules", &serde_json::json!({"id": b, "fromView": true}));
    assert!(r.is_err_and(|e| e.to_string().contains("would make this album include itself")), "refused");
    assert_eq!(s.catalog.album(lightcraft_catalog::AlbumId(b)).unwrap().smart, before, "B unchanged");
    assert!(s.catalog.smart_album_problems(lightcraft_catalog::AlbumId(b)).is_empty());
}

/// A rule that stops checking later (the album it tests is deleted) doesn't lock up what doesn't
/// touch it: the filter bar keeps working, and an album's other settings can still be edited. A
/// change to the rules themselves is still checked.
#[test]
fn a_stale_rule_doesnt_block_other_changes() {
    let mut s = crate::Session::with_demo();
    let trip = s.execute("album.create", &serde_json::json!({"name": "Trip", "addSelected": false})).unwrap()["id"].as_u64().unwrap();
    let rules = serde_json::json!({"rules": [{"field": "album", "op": "isNot", "value": trip}]});
    s.execute("library.filter", &serde_json::json!({"ruleSet": rules})).unwrap();
    let smart =
        s.execute("album.createSmart", &serde_json::json!({"name": "Not Trip", "rules": {"ruleSet": rules}})).unwrap()["id"].as_u64().unwrap();
    s.execute("album.delete", &serde_json::json!({"id": trip})).unwrap();
    // the filter bar: a rating still applies on top of the stale rule
    s.execute("library.filter", &serde_json::json!({"rating": 3})).unwrap();
    assert_eq!(s.filter.rating, 3);
    // the album: a partial edit that leaves its rules alone
    s.execute("album.setRules", &serde_json::json!({"id": smart, "rules": {"rating": 2}})).unwrap();
    // changing the rules is still checked
    let bad = serde_json::json!({"ruleSet": {"rules": [{"field": "rating", "op": "gte", "value": 9}]}});
    assert!(s.execute("library.filter", &bad).is_err());
    assert!(s.execute("album.setRules", &serde_json::json!({"id": smart, "rules": bad})).is_err());
}

/// album.setRules refuses a loop through the album filter as well as through the rules.
#[test]
fn an_album_filter_loop_is_refused() {
    let mut s = crate::Session::with_demo();
    let a = s.execute("album.createSmart", &serde_json::json!({"name": "A", "rules": {"rating": 2}})).unwrap()["id"].as_u64().unwrap();
    let r = s.execute("album.setRules", &serde_json::json!({"id": a, "rules": {"album": a}}));
    assert!(r.is_err_and(|e| e.to_string().contains("include itself")), "refused");
    assert_eq!(s.catalog.album(lightcraft_catalog::AlbumId(a)).unwrap().smart.as_ref().and_then(|f| f.album), None);
}

/// Given a library whose thumbnail cache is from before (`.jpg` files in `thumbs`), when it is
/// opened, then the cache is tidied in the background with a row in the activity stack: the
/// thumbnails are taken over under a name that is no picture's, the folder is tagged as a
/// cache, and the next time the library opens there is nothing to tidy and no row.
// Fails under full-suite load and passes solo; quarantined until #4428 is fixed.
#[ignore = "flaky: #4428"]
#[test]
fn a_thumbnail_cache_from_before_is_tidied_in_the_background_when_the_library_opens() {
    let dir = temp_dir("tidy-thumbs");
    let mut s = Session::new().with_fs();
    s.open_library(&dir, true).unwrap();
    assert!(s.activity.list().is_empty(), "a new library has nothing to tidy");
    s.close_library().unwrap();
    drop(s);
    // the cache as an older build left it
    let thumbs = dir.join("thumbs");
    let _ = std::fs::remove_dir_all(&thumbs);
    let img = lightcraft_raster::Rgba8 { width: 32, height: 20, data: vec![[90, 120, 150, 255]; 640] };
    let jpeg = lightcraft_preview::encode_jpeg(&img).unwrap();
    let names: Vec<String> = (0..2000u16).map(|i| lightcraft_preview::hash_bytes(&i.to_le_bytes()).to_string()).collect();
    for hex in &names {
        std::fs::create_dir_all(thumbs.join(&hex[..2])).unwrap();
        std::fs::write(thumbs.join(&hex[..2]).join(format!("{hex}.jpg")), &jpeg).unwrap();
    }

    let mut s = Session::new().with_fs();
    s.open_library(&dir, true).unwrap();
    // (two thousand files to rename: the row is there when the library has just opened)
    let rows = s.activity.list();
    assert!(rows.iter().any(|r| r.kind == "cache" && r.label == "Tidying the thumbnail cache" && r.cancellable), "{rows:?}");
    let t0 = std::time::Instant::now();
    while !s.activity.list().is_empty() && t0.elapsed() < std::time::Duration::from_secs(20) {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(s.activity.list().is_empty());
    for hex in &names {
        let shard = thumbs.join(&hex[..2]);
        assert!(shard.join(format!("{hex}.lcthumb")).is_file() && !shard.join(format!("{hex}.jpg")).exists(), "{hex}");
    }
    assert!(thumbs.join("CACHEDIR.TAG").is_file());
    s.close_library().unwrap();
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(&dir, true).unwrap();
    assert!(s.activity.list().is_empty(), "tidied once");
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_hold_of_the_view_is_kept_with_the_library_and_holds_nothing_over_from_another() {
    let dir = temp_dir("holdview");
    let mut s = open(&dir, true);
    assert!(!s.hold_view, "off in a library that never asked for it");
    s.execute("library.holdView", &json!({"on": true})).unwrap();
    // a filter over the demo photos, and one of them edited out from under it: held
    s.execute("library.filter", &json!({"rating": 0, "flag": "none"})).unwrap();
    let shown = s.visible_cloned();
    let id = *shown.first().expect("the seeded library has unflagged photos");
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("photo.flag", &json!({"flag": "pick"})).unwrap();
    assert!(s.visible_cloned().contains(&id));
    s.close_library().unwrap();
    drop(s);
    // opened again: the hold is on, and what was held is not (a library opens on what matches)
    let mut s = open(&dir, false);
    assert!(s.hold_view);
    s.execute("library.filter", &json!({"rating": 0, "flag": "none"})).unwrap();
    assert!(!s.visible_cloned().contains(&id));
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_selection_restored_from_view_json_names_each_photo_once() {
    // `view.json` is a plain file a user, a sync tool or another version can leave with a photo listed twice;
    // the selection never repeats one (a count, a batch or a toast would count it twice)
    let dir = temp_dir("view-dup-selection");
    let mut s = open(&dir, true);
    let ids = s.visible_cloned();
    s.execute("library.select", &json!({"ids": [ids[1].0, ids[2].0], "active": ids[1].0})).unwrap();
    s.close_library().unwrap();
    drop(s);
    let path = dir.join("view.json");
    let mut view: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    view["selection"]["ids"] = json!([ids[1].0, ids[1].0, ids[2].0, ids[1].0]);
    std::fs::write(&path, serde_json::to_vec(&view).unwrap()).unwrap();
    let s = open(&dir, false);
    assert_eq!(s.selection.ids, [ids[1], ids[2]], "first mention kept, in order");
    assert_eq!(s.selection.active, Some(ids[1]));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #4411: a regular album sorted by Capture Date lists its photos by capture date, as All Photos does,
/// not in the order they were added to the album; descending is the reverse of ascending.
#[test]
fn an_album_sorted_by_capture_date_follows_capture_dates_not_the_order_added() {
    let mut s = crate::Session::with_demo();
    let ids: Vec<_> = s.catalog.photos().take(4).map(|p| p.id).collect();
    for (i, id) in ids.iter().enumerate() {
        let captured = Some(format!("2020-0{}-01T10:00:00", i + 1));
        s.catalog.apply(lightcraft_catalog::Op::SetCaptured { id: *id, captured }).unwrap();
    }
    // added neither oldest first nor newest first
    let added = [ids[2], ids[0], ids[3], ids[1]];
    let album = s.execute("album.create", &json!({"name": "Mixed"})).unwrap()["id"].as_u64().unwrap();
    s.execute("album.addPhotos", &json!({"id": album, "ids": added.iter().map(|id| id.0).collect::<Vec<_>>()})).unwrap();

    for ascending in [false, true] {
        s.execute("library.sort", &json!({"key": "captureDate", "ascending": ascending})).unwrap();
        s.execute("library.source", &json!({"kind": "all"})).unwrap();
        let expected: Vec<_> = s.visible_cloned().into_iter().filter(|id| added.contains(id)).collect();
        s.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();
        let shown = s.visible_cloned();
        assert_eq!(shown, expected, "ascending={ascending}: the album follows the capture dates, as All Photos does");
        assert_ne!(shown, added, "ascending={ascending}: not the order they were added");
    }
}

/// Grouped by folder, a folder's photos stand together even when two events overlap in time, the folder
/// with the newest photo first; edits keep the order, and the choice is there after the library is reopened.
#[test]
fn grouping_by_folder_gathers_each_folder_and_is_remembered() {
    let root = temp_dir("group-folder");
    let dir = root.join("Library");
    let mut s = Session::new().with_fs();
    s.open_library(&dir, false).unwrap();
    let photo = [
        ("2025/Picnic", "a", "2025-06-01T10:00:00"),
        ("2026/Fair", "b", "2026-03-01T10:00:00"),
        ("2026/Picnic", "c", "2026-03-02T10:00:00"),
        ("2026/Fair", "d", "2026-03-03T10:00:00"),
    ];
    let mut ids = Vec::new();
    for (i, (folder, name, captured)) in photo.iter().enumerate() {
        let path = root.join("Photos").join(folder).join(format!("{name}.png"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let img = lightcraft_raster::Rgba8 { width: 8, height: 8, data: vec![[i as u8 * 40, 9, 9, 255]; 64] };
        let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        std::fs::write(&path, png).unwrap();
        let r = s.execute("library.import", &json!({"paths": [path]})).unwrap();
        let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
        s.catalog.apply(lightcraft_catalog::Op::SetCaptured { id, captured: Some((*captured).into()) }).unwrap();
        ids.push(id);
    }
    s.execute("library.sort", &json!({"key": "captureDate", "ascending": false})).unwrap();
    assert_eq!(s.visible_cloned(), [ids[3], ids[2], ids[1], ids[0]], "by date the two events mix");

    let labels = |s: &mut Session| -> Vec<(String, u64)> {
        let g = s.execute("library.groups", &json!({})).unwrap();
        g.as_array().unwrap().iter().map(|x| (x["label"].as_str().unwrap().to_string(), x["count"].as_u64().unwrap())).collect()
    };
    // asked for by folder while the grid is by date: one group per folder all the same
    let by_folder = s.execute("library.groups", &json!({"by": "folder"})).unwrap();
    let counts: Vec<u64> = by_folder.as_array().unwrap().iter().map(|g| g["count"].as_u64().unwrap()).collect();
    assert_eq!(counts, [2, 1, 1], "{by_folder}");
    let grouped = [("Fair".to_string(), 2), ("2026/Picnic".to_string(), 1), ("2025/Picnic".to_string(), 1)];
    s.execute("library.sort", &json!({"group": "folder"})).unwrap();
    assert_eq!(s.visible_cloned(), [ids[3], ids[1], ids[2], ids[0]]);
    assert_eq!(labels(&mut s), grouped);

    // an edit that makes the other event the newest moves it up whole
    s.catalog.apply(lightcraft_catalog::Op::SetCaptured { id: ids[2], captured: Some("2026-04-01T10:00:00".into()) }).unwrap();
    assert_eq!(s.visible_cloned(), [ids[2], ids[3], ids[1], ids[0]]);
    // any other sort groups too
    s.execute("library.sort", &json!({"key": "fileName", "ascending": true})).unwrap();
    assert_eq!(s.visible_cloned(), [ids[0], ids[1], ids[3], ids[2]]);

    // chosen in Recently Deleted, whose own sort is saved too
    s.execute("library.source", &json!({"kind": "recentlyDeleted"})).unwrap();
    s.execute("library.sort", &json!({"group": "folder"})).unwrap();
    s.execute("library.source", &json!({"kind": "all"})).unwrap();

    s.close_library().unwrap();
    drop(s);
    // a build that doesn't know this grouping finds one it does
    let view: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("view.json")).unwrap()).unwrap();
    assert_eq!((&view["sort"]["group"], &view["deleted_sort"]["group"]), (&json!("auto"), &json!("auto")), "{view}");
    let mut s = open(&dir, false);
    assert_eq!(s.sort.group, lightcraft_catalog::GroupBy::Folder);
    assert_eq!(s.visible_cloned(), [ids[0], ids[1], ids[3], ids[2]]);
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&root);
}
