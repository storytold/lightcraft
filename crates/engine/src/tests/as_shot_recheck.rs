//! White balance commands on a raw whose stored as-shot white balance an earlier build got wrong (issue #6754).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use lightcraft_catalog::{MediaKind, PhotoId};
use serde_json::{Value, json};

use super::TestDir;
use crate::Session;

/// What an earlier build stored for a downsized Sony raw.
const WRONG: (f64, f64) = (1691.0, -190.0);
const RIGHT: (f64, f64) = (4500.0, 20.0);

/// A session whose files probe as raws edited in Kelvin and shot at `white`; `reads` counts the probes.
fn probing(s: &mut Session, white: (f64, f64), reads: &Arc<AtomicUsize>) {
    let reads = reads.clone();
    s.media.file_probe = Some(Arc::new(move |path| {
        reads.fetch_add(1, Ordering::Relaxed);
        Ok(crate::media::ProbeInfo {
            // (each file has content of its own)
            content_hash: std::path::Path::new(path).file_name().map(|name| name.to_string_lossy().into_owned()),
            kind: MediaKind::Raw,
            format: "DNG".into(),
            width: 60,
            height: 40,
            as_shot_wb: Some(white),
            ..Default::default()
        })
    }));
}

/// Two raws imported while their white was read as `stored`; the first is the active one. The files read as
/// [`RIGHT`] now. The directory comes first, so that it goes after the session that uses its files.
fn imported(tag: &str, stored: (f64, f64)) -> (TestDir, Session, Vec<PhotoId>, Arc<AtomicUsize>) {
    imported_files(tag, stored, &["a.dng", "b.dng"])
}

/// [`imported`] for raws of these `names`.
fn imported_files(tag: &str, stored: (f64, f64), names: &[&str]) -> (TestDir, Session, Vec<PhotoId>, Arc<AtomicUsize>) {
    let dir = TestDir::new(&format!("as-shot-recheck-{tag}"));
    let paths: Vec<String> = names.iter().map(|n| dir.join(n).to_string_lossy().into_owned()).collect();
    for (i, p) in paths.iter().enumerate() {
        std::fs::write(p, [i as u8; 16]).unwrap();
    }
    let mut s = Session::new().with_fs();
    let reads = Arc::new(AtomicUsize::new(0));
    probing(&mut s, stored, &reads);
    s.execute("library.import", &json!({"paths": paths})).unwrap();
    let ids: Vec<PhotoId> = s.catalog.photos().map(|p| p.id).collect();
    assert_eq!(ids.len(), names.len());
    s.execute("library.select", &json!({"ids": [ids[0].0]})).unwrap();
    probing(&mut s, RIGHT, &reads);
    reads.store(0, Ordering::Relaxed);
    (dir, s, ids, reads)
}

fn wb(s: &Session, id: PhotoId) -> (f64, f64) {
    let d = s.develop_of(id).unwrap();
    (d.wb.temp, d.wb.tint)
}

/// A preset that names the temperature and no tint.
fn warm() -> lightcraft_develop::Preset {
    lightcraft_develop::Preset {
        id: "user.warm".into(),
        name: "Warm".into(),
        group: "User".into(),
        settings: json!({"wb": {"temp": 5500.0, "scale": "kelvin"}}),
        builtin: false,
        favorite: false,
    }
}

#[test]
fn an_edit_of_one_white_balance_number_starts_from_the_white_the_file_has_now() {
    let preset = warm();
    let cases: [(&str, fn(PhotoId) -> Value); 7] = [
        ("develop.set", |id| json!({"ids": [id.0], "control": "wb.temp", "value": 5500})),
        ("develop.set", |_| json!({"control": "wb.temp", "value": 5500})),
        ("develop.adjust", |_| json!({"control": "wb.temp", "delta": 1000})),
        ("develop.quickAdjust", |id| json!({"ids": [id.0], "control": "wb.temp", "delta": 1000})),
        ("develop.wb", |_| json!({"temp": 5500})),
        ("develop.merge", |_| json!({"settings": {"wb": {"temp": 5500.0, "scale": "kelvin"}}})),
        ("preset.apply", |_| json!({"id": "user.warm"})),
    ];
    for (i, (command, params)) in cases.into_iter().enumerate() {
        let (_dir, mut s, ids, reads) = imported(&format!("cmd{i}"), WRONG);
        s.add_presets(vec![preset.clone()]);
        let preset_id = s.presets.last().unwrap().id.clone();
        let mut params = params(ids[0]);
        if command == "preset.apply" {
            params["id"] = json!(preset_id);
        }
        let undo = s.undo.len();
        s.execute(command, &params).unwrap();
        let (temp, tint) = wb(&s, ids[0]);
        assert!((temp - 5500.0).abs() < 1.0 && (tint - RIGHT.1).abs() < 0.5, "{command}: {temp} / {tint}");
        assert_eq!(s.catalog.photo(ids[0]).unwrap().as_shot_wb, Some(RIGHT), "{command}");
        assert_eq!(s.undo.len(), undo + 1, "{command}: only the edit is an undo step");
        s.execute(command, &params).unwrap();
        assert_eq!(reads.load(Ordering::Relaxed), 1, "{command}: read once, and only the edited photo");
    }
}

/// A photo and its virtual copies get the right white from one read of their file.
#[test]
fn virtual_copies_share_the_read_of_their_file() {
    for (command, params) in [("develop.set", json!({"control": "wb.temp", "value": 5500})), ("preset.apply", json!({"id": "user.warm"}))] {
        let (_dir, mut s, ids, reads) = imported("copies", WRONG);
        s.presets.push(warm());
        s.execute("photo.virtualCopy", &json!({"ids": [ids[0].0]})).unwrap();
        let copy = s.catalog.photos().find(|p| p.copy_of == Some(ids[0])).unwrap().id;
        let mut params = params;
        params["ids"] = json!([ids[0].0, copy.0]);
        s.execute(command, &params).unwrap();
        for id in [ids[0], copy] {
            assert_eq!((s.catalog.photo(id).unwrap().as_shot_wb, wb(&s, id)), (Some(RIGHT), (5500.0, RIGHT.1)), "{command}");
        }
        assert_eq!(reads.load(Ordering::Relaxed), 1, "{command}");
    }
}

/// A scale once recorded for the file, which its camera has by itself now, doesn't stop the value from being read.
#[test]
fn a_recorded_scale_that_is_no_longer_needed_keeps_the_new_white() {
    let (_dir, mut s, ids, _) = imported("scale", WRONG);
    s.catalog.apply(lightcraft_catalog::Op::SetSourceWb { id: ids[0], wb: Some(WRONG), relative: Some(false) }).unwrap();
    s.execute("develop.set", &json!({"control": "wb.temp", "value": 5500})).unwrap();
    assert_eq!(wb(&s, ids[0]), (5500.0, RIGHT.1));
}

/// Naming Custom with the one number doesn't bring back the stored tint, which As Shot never showed; at half amount too.
#[test]
fn one_number_named_with_custom_starts_from_the_same_white() {
    let settings = json!({"wb": {"mode": "custom", "temp": 5500.0, "scale": "kelvin"}});
    let preset = lightcraft_develop::Preset {
        id: "user.warm-custom".into(),
        name: "Warm".into(),
        group: "User".into(),
        settings: settings.clone(),
        builtin: false,
        favorite: false,
    };
    let cases = [
        ("develop.merge", json!({"settings": settings}), 5500.0),
        ("preset.apply", json!({}), 5500.0),
        ("preset.apply", json!({"amount": 50}), 5000.0),
    ];
    for (i, (command, mut params, expected)) in cases.into_iter().enumerate() {
        let (_dir, mut s, ids, _) = imported(&format!("custom{i}"), WRONG);
        if command == "preset.apply" {
            s.add_presets(vec![preset.clone()]);
            params["id"] = json!(s.presets.last().unwrap().id);
        }
        s.execute(command, &params).unwrap();
        let (temp, tint) = wb(&s, ids[0]);
        assert!((temp - expected).abs() < 1.0 && (tint - RIGHT.1).abs() < 0.5, "{command} {params}: {temp} / {tint}");
    }
}

/// Whatever the edit of the active photo needs itself, the photos Auto Sync carries its Temp to keep their own tint.
#[test]
fn auto_sync_starts_each_photo_from_its_own_white() {
    let edits = [
        ("develop.set", json!({"control": "wb.temp", "value": 5500})),
        ("develop.resetControl", json!({"control": "wb.temp"})),
        ("develop.merge", json!({"settings": {"wb": {"mode": "custom", "temp": 5500.0, "tint": 10.0, "scale": "kelvin"}}})),
    ];
    for (i, (command, params)) in edits.into_iter().enumerate() {
        let (_dir, mut s, ids, _) = imported(&format!("sync{i}"), WRONG);
        s.execute("develop.wb", &json!({"temp": 3000, "tint": 10})).unwrap();
        s.execute("library.select", &json!({"ids": [ids[0].0, ids[1].0]})).unwrap();
        s.auto_sync = true;
        s.execute(command, &params).unwrap();
        let (active, other) = (wb(&s, ids[0]), wb(&s, ids[1]));
        assert!(active.0 != 3000.0 && active.1 == 10.0, "{command}: {active:?}");
        assert_eq!(other, (active.0, RIGHT.1), "{command}");
    }
}

/// An edit that names both numbers changes only the Temp when its tint is the one the photo was shot at, whatever tint
/// the catalog had for it: the photo Auto Sync carries it to keeps its own.
#[test]
fn auto_sync_carries_only_the_number_that_moved() {
    let (_dir, mut s, ids, _) = imported("moved", WRONG);
    s.execute("library.select", &json!({"ids": [ids[1].0]})).unwrap();
    s.execute("develop.wb", &json!({"temp": 3000, "tint": 42})).unwrap();
    s.execute("library.select", &json!({"ids": [ids[0].0, ids[1].0], "active": ids[0].0})).unwrap();
    s.auto_sync = true;
    s.execute("develop.merge", &json!({"settings": {"wb": {"mode": "custom", "temp": 5500.0, "tint": RIGHT.1, "scale": "kelvin"}}})).unwrap();
    assert_eq!((wb(&s, ids[0]), wb(&s, ids[1])), ((5500.0, RIGHT.1), (5500.0, 42.0)));
}

/// The active photo need not be a selected one: its own stored white still says which number moved.
#[test]
fn auto_sync_reads_the_white_of_an_active_photo_outside_the_selection() {
    let (_dir, mut s, ids, _) = imported_files("outside", WRONG, &["a.dng", "b.dng", "c.dng"]);
    for (id, tint) in [(ids[1], 42), (ids[2], 7)] {
        s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
        s.execute("develop.wb", &json!({"temp": 3000, "tint": tint})).unwrap();
    }
    s.selection = crate::Selection { ids: vec![ids[1], ids[2]], active: Some(ids[0]) };
    s.auto_sync = true;
    s.execute("develop.merge", &json!({"settings": {"wb": {"mode": "custom", "temp": 5500.0, "tint": RIGHT.1, "scale": "kelvin"}}})).unwrap();
    assert_eq!(ids.iter().map(|&id| wb(&s, id)).collect::<Vec<_>>(), [(5500.0, RIGHT.1), (5500.0, 42.0), (5500.0, 7.0)]);
}

/// Another raw at the photo's path now isn't the photo: its white isn't recorded, nor is it read at every edit. The same
/// where the catalog or the read has no content hash: the path and the size don't tell that it is the photo's file. When
/// the catalog has none, the file isn't read at all.
#[test]
fn only_the_white_of_the_photos_own_file_is_taken() {
    let cases = [
        (Some("photo:dup2"), Some("photo"), RIGHT),
        (Some("photo:dup2"), Some("another"), WRONG),
        (None, Some("photo"), WRONG),
        (Some("photo"), None, WRONG),
        (None, None, WRONG),
        (Some(""), Some(""), WRONG),
    ];
    for (i, (stored, found, white)) in cases.into_iter().enumerate() {
        let (_dir, mut s, ids, reads) = imported(&format!("content{i}"), WRONG);
        let p = s.catalog.photo(ids[0]).unwrap().clone();
        let op = lightcraft_catalog::Op::SetContent {
            id: ids[0],
            width: p.width,
            height: p.height,
            file_size: p.file_size,
            content_hash: stored.map(str::to_owned),
            preview_only: None,
            preview_checked: p.preview_checked.clone(),
        };
        s.catalog.apply(op).unwrap();
        let probe = s.media.file_probe.clone().unwrap();
        s.media.file_probe =
            Some(Arc::new(move |path| probe(path).map(|info| crate::media::ProbeInfo { content_hash: found.map(str::to_owned), ..info })));
        for temp in [5500, 5600] {
            s.execute("develop.set", &json!({"control": "wb.temp", "value": temp})).unwrap();
        }
        let read = usize::from(stored.is_some_and(|hash| !hash.is_empty()));
        assert_eq!((s.catalog.photo(ids[0]).unwrap().as_shot_wb, reads.load(Ordering::Relaxed)), (Some(white), read), "{stored:?}, {found:?}");
        assert_eq!(wb(&s, ids[0]).0, 5600.0, "{stored:?}, {found:?}: the edit is made");
    }
}

/// Another file at the photo's path is read once, or at each edit where its size and time can't be told. When the photo's
/// own is put back, the next edit reads that.
#[test]
fn a_file_that_is_put_back_is_read_again() {
    for stamped in [true, false] {
        let (dir, mut s, ids, reads) = imported(&format!("put-back-{stamped}"), WRONG);
        let own = s.media.file_probe.clone().unwrap();
        let probe = own.clone();
        s.media.file_probe =
            Some(Arc::new(move |path| probe(path).map(|info| crate::media::ProbeInfo { content_hash: Some("another".into()), ..info })));
        let edit = |s: &mut Session, temp: f64| s.execute("develop.set", &json!({"control": "wb.temp", "value": temp})).unwrap();
        if stamped {
            std::fs::write(dir.join("a.dng"), [7; 20]).unwrap();
        } else {
            // (a folder is there, but has no stamp; the probe answers all the same)
            std::fs::remove_file(dir.join("a.dng")).unwrap();
            std::fs::create_dir(dir.join("a.dng")).unwrap();
        }
        edit(&mut s, 5500.0);
        edit(&mut s, 5600.0);
        let before = reads.load(Ordering::Relaxed);
        assert_eq!(before, if stamped { 1 } else { 2 }, "stamped: {stamped}");
        if !stamped {
            std::fs::remove_dir(dir.join("a.dng")).unwrap();
        }
        std::fs::write(dir.join("a.dng"), [0; 16]).unwrap();
        s.media.file_probe = Some(own);
        edit(&mut s, 5700.0);
        let read = (s.catalog.photo(ids[0]).unwrap().as_shot_wb, reads.load(Ordering::Relaxed));
        assert_eq!(read, (Some(RIGHT), before + 1), "stamped: {stamped}");
    }
}

/// So is one that is put back while a command goes through a photo and its virtual copies: what was read of the other file is
/// not taken for what this one holds, for any of them.
#[test]
fn a_file_put_back_between_a_photo_and_its_copy_is_read_again_for_both() {
    for (command, params) in [("develop.set", json!({"control": "wb.temp", "value": 5500})), ("preset.apply", json!({"id": "user.warm"}))] {
        let (dir, mut s, ids, reads) = imported("put-back-between", WRONG);
        s.presets.push(warm());
        s.execute("photo.virtualCopy", &json!({"ids": [ids[0].0]})).unwrap();
        let copy = s.catalog.photos().find(|p| p.copy_of == Some(ids[0])).unwrap().id;
        let own = s.media.file_probe.clone().unwrap();
        let (probe, file) = (own.clone(), dir.join("a.dng"));
        std::fs::write(&file, [7; 20]).unwrap();
        s.media.file_probe = Some(Arc::new(move |path| {
            let info = probe(path).map(|info| crate::media::ProbeInfo { content_hash: Some("another".into()), ..info });
            std::fs::write(&file, [0; 16]).unwrap();
            info
        }));
        let mut params = params;
        params["ids"] = json!([ids[0].0, copy.0]);
        s.execute(command, &params).unwrap();
        assert_eq!(reads.load(Ordering::Relaxed), 1, "{command}");
        s.media.file_probe = Some(own);
        s.execute(command, &params).unwrap();
        for id in [ids[0], copy] {
            assert_eq!(s.catalog.photo(id).unwrap().as_shot_wb, Some(RIGHT), "{command}");
        }
    }
}

/// A smart preview from before the fix, loaded while the original was offline, doesn't bring its wrong white back.
#[test]
fn an_old_smart_preview_does_not_override_the_corrected_white() {
    let (_dir, mut s, ids, _) = imported("proxy", WRONG);
    for (white, kept) in [(WRONG, RIGHT), ((5000.0, 5.0), (5000.0, 5.0))] {
        let info = lightcraft_pipeline::SourceInfo { raw: true, as_shot_temp: white.0, as_shot_tint: white.1, ..Default::default() };
        let mut preview = crate::media::DecodedSource::new(Arc::new(lightcraft_raster::Rgb32f::new(6, 4)), Some(info));
        preview.from_proxy = true;
        assert!(s.media.insert_source(ids[0], crate::media::SourceLevel::Preview, preview));
        s.execute("develop.set", &json!({"control": "wb.temp", "value": 5500})).unwrap();
        assert_eq!(s.catalog.photo(ids[0]).unwrap().as_shot_wb, Some(RIGHT));
        let info = s.source_info(ids[0]);
        assert_eq!((info.as_shot_temp, info.as_shot_tint), kept, "a preview that says {white:?}");
        if white == WRONG {
            assert_eq!(wb(&s, ids[0]), (5500.0, RIGHT.1));
        }
    }
}

/// Settings that are refused leave the photo's stored white as it was, and its file unread; the next ones that are taken
/// start from the file's.
#[test]
fn refused_settings_record_no_white() {
    let refused = json!({"wb": {"temp": 5500.0, "scale": "kelvin"}, "light": {"exposure": "bright"}});
    let preset = lightcraft_develop::Preset {
        id: "user.refused".into(),
        name: "Refused".into(),
        group: "User".into(),
        settings: refused.clone(),
        builtin: false,
        favorite: false,
    };
    let (_dir, mut s, ids, reads) = imported("refused", WRONG);
    let before = s.develop_of(ids[0]).unwrap();
    let logged = s.pending_log.len();
    assert!(s.execute("develop.merge", &json!({"settings": refused})).is_err());
    assert_eq!(s.pending_log.len(), logged, "nothing is written");
    assert_eq!(s.develop_of(ids[0]).unwrap(), before);
    assert_eq!((s.catalog.photo(ids[0]).unwrap().as_shot_wb, reads.load(Ordering::Relaxed)), (Some(WRONG), 0));

    s.execute("develop.merge", &json!({"settings": {"wb": {"temp": 5500.0, "scale": "kelvin"}}})).unwrap();
    assert_eq!((wb(&s, ids[0]), reads.load(Ordering::Relaxed)), ((5500.0, RIGHT.1), 1));

    // (White Balance named as Custom takes the photo's white over for the merge: that stays out too)
    let mut custom = preset.clone();
    custom.id = "user.refusedCustom".into();
    custom.settings["wb"]["mode"] = json!("custom");
    let (_dir, mut s, ids, reads) = imported("refused preset", WRONG);
    s.presets.extend([preset, custom]);
    let before = s.develop_of(ids[0]).unwrap();
    for id in ["user.refused", "user.refusedCustom"] {
        s.execute("preset.apply", &json!({"id": id})).unwrap();
        assert_eq!(s.develop_of(ids[0]).unwrap().wb, before.wb, "{id}");
        assert_eq!((s.catalog.photo(ids[0]).unwrap().as_shot_wb, reads.load(Ordering::Relaxed)), (Some(WRONG), 0), "{id}");
    }
}

/// Settings that measure a negative again decode its file, which brings the white it has now. The number they leave alone
/// is that white's.
#[test]
fn a_white_that_a_measurement_brings_counts_for_the_other_number() {
    let (_dir, mut s, ids, _) = imported("measured", WRONG);
    let measured = json!({"base": [0.8, 0.6, 0.4], "black": [0.7, 0.5, 0.3], "white": [0.1, 0.1, 0.1]});
    s.execute("develop.merge", &json!({"settings": {"negative": {"enabled": true, "measured": measured}}})).unwrap();
    assert_eq!(s.catalog.photo(ids[0]).unwrap().as_shot_wb, Some(WRONG), "not decoded yet");
    decoding_a_scan(&mut s, &Arc::default());
    let settings = json!({"wb": {"temp": 5500.0, "scale": "kelvin"}, "negative": {"measure_neutral": false}});
    s.execute("develop.merge", &json!({"settings": settings})).unwrap();
    assert_eq!(s.catalog.photo(ids[0]).unwrap().as_shot_wb, Some(RIGHT));
    assert_eq!(wb(&s, ids[0]), (5500.0, RIGHT.1));

    // the same for a preset on two photos without a content hash, whose headers aren't read for their white
    let preset = lightcraft_develop::Preset {
        id: "user.scan".into(),
        name: "Scan".into(),
        group: "User".into(),
        settings: json!({"wb": {"mode": "custom", "temp": 5500.0, "scale": "kelvin"}, "negative": {"measure_neutral": false}}),
        builtin: false,
        favorite: false,
    };
    for (amount, temp) in [(100, 5500.0), (50, 5000.0)] {
        let (_dir, mut s, ids, _) = imported(&format!("measured-preset{amount}"), WRONG);
        for &id in &ids {
            let p = s.catalog.photo(id).unwrap().clone();
            let op = lightcraft_catalog::Op::SetContent {
                id,
                width: p.width,
                height: p.height,
                file_size: p.file_size,
                content_hash: None,
                preview_only: None,
                preview_checked: p.preview_checked.clone(),
            };
            s.catalog.apply(op).unwrap();
            s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
            // (with a tint stored under As Shot, which never showed it)
            let white = json!({"mode": "asShot", "temp": 5000.0, "tint": 35.0, "scale": "kelvin"});
            s.execute("develop.merge", &json!({"settings": {"wb": white, "negative": {"enabled": true, "measured": measured}}})).unwrap();
            assert_eq!(s.catalog.photo(id).unwrap().as_shot_wb, Some(WRONG), "not decoded yet");
        }
        let loads = Arc::new(AtomicUsize::new(0));
        decoding_a_scan(&mut s, &loads);
        let before = s.develop_of(ids[0]).unwrap().negative.measured;
        s.add_presets(vec![preset.clone()]);
        let params = json!({"id": s.presets.last().unwrap().id, "ids": [ids[0].0, ids[1].0], "amount": amount});
        s.execute("preset.apply", &params).unwrap();
        for &id in &ids {
            let (t, tint) = wb(&s, id);
            assert!((t - temp).abs() < 1.0 && (tint - RIGHT.1).abs() < 0.5, "{amount} %: {t} / {tint}");
            let d = s.develop_of(id).unwrap();
            let kept = !d.negative.measure_neutral && d.negative.measured.is_some() && d.negative.measured != before;
            assert!(kept, "{amount} %: the new measurement");
        }
        assert_eq!(loads.load(Ordering::Relaxed), ids.len(), "{amount} %: one read of each photo");
    }
}

/// The photo's decode gives a scan that can be measured, with [`RIGHT`] as its white; `loads` counts them.
fn decoding_a_scan(s: &mut Session, loads: &Arc<AtomicUsize>) {
    let loads = loads.clone();
    s.media.file_loader = Some(Arc::new(move |_, _, _| {
        loads.fetch_add(1, Ordering::Relaxed);
        let info = lightcraft_pipeline::SourceInfo { raw: true, as_shot_temp: RIGHT.0, as_shot_tint: RIGHT.1, ..Default::default() };
        let mut scan = lightcraft_raster::Rgb32f::filled(60, 40, [0.0; 3]);
        for (i, px) in scan.data.iter_mut().enumerate() {
            let v = 0.05 + 0.6 * (i % 60) as f32 / 59.0;
            *px = [v, v * 0.7, v * 0.5];
        }
        Ok((scan, info))
    }));
}

/// A file that can't be read is tried once in a drag, not at every step, and again by the next edit. So is each of two.
#[test]
fn a_drag_tries_an_unreadable_file_once() {
    let (_dir, mut s, ids, reads) = imported("drag", WRONG);
    let count = reads.clone();
    s.media.file_probe = Some(Arc::new(move |_| {
        count.fetch_add(1, Ordering::Relaxed);
        Err("damaged".into())
    }));
    s.begin_interaction("Temp").unwrap();
    for temp in [5000, 5200, 5500] {
        s.execute("develop.set", &json!({"control": "wb.temp", "value": temp})).unwrap();
    }
    assert_eq!(reads.load(Ordering::Relaxed), 1);
    for temp in [5600, 5700] {
        s.execute("develop.set", &json!({"ids": [ids[0].0, ids[1].0], "control": "wb.temp", "value": temp})).unwrap();
    }
    s.end_interaction().unwrap();
    assert_eq!(reads.load(Ordering::Relaxed), 2, "the other photo once too");
    s.execute("develop.set", &json!({"control": "wb.temp", "value": 5800})).unwrap();
    assert_eq!(reads.load(Ordering::Relaxed), 3);
}

/// With Auto Sync, an edit whose photo can't be read goes on with the white it started from: the file isn't tried again
/// for the same command, nor when a drag ends, where a white read only then would make the Tint that didn't move look
/// like a change to carry to the other photos.
#[test]
fn an_edit_keeps_the_white_it_started_from() {
    for drag in [false, true] {
        let (_dir, mut s, ids, reads) = imported(&format!("started-{drag}"), WRONG);
        s.execute("library.select", &json!({"ids": [ids[1].0]})).unwrap();
        s.execute("develop.wb", &json!({"temp": 3000, "tint": 42})).unwrap();
        s.execute("library.select", &json!({"ids": [ids[0].0, ids[1].0], "active": ids[0].0})).unwrap();
        s.auto_sync = true;
        reads.store(0, Ordering::Relaxed);
        let count = reads.clone();
        s.media.file_probe = Some(Arc::new(move |_| {
            count.fetch_add(1, Ordering::Relaxed);
            Err("in use".into())
        }));
        if drag {
            s.execute("develop.beginInteraction", &json!({"label": "Temp"})).unwrap();
        }
        s.execute("develop.set", &json!({"control": "wb.temp", "value": 5500})).unwrap();
        if drag {
            // readable from here on
            probing(&mut s, RIGHT, &reads);
            s.execute("develop.endInteraction", &json!({})).unwrap();
        }
        assert_eq!((wb(&s, ids[0]).0, wb(&s, ids[1])), (5500.0, (5500.0, 42.0)), "drag: {drag}");
        assert_eq!(reads.load(Ordering::Relaxed), 1, "drag: {drag}");
    }
}

/// The photo's decode gives its files' pixels with [`RIGHT`] as their white; `loads` counts them.
fn decoding(s: &mut Session, loads: &Arc<AtomicUsize>) {
    let loads = loads.clone();
    s.media.file_loader = Some(Arc::new(move |_, _, _| {
        loads.fetch_add(1, Ordering::Relaxed);
        let info = lightcraft_pipeline::SourceInfo { raw: true, as_shot_temp: RIGHT.0, as_shot_tint: RIGHT.1, ..Default::default() };
        Ok((lightcraft_raster::Rgb32f::filled(60, 40, [0.3, 0.25, 0.2]), info))
    }));
}

/// A decode that arrives in a drag, after a header that couldn't be read, brings the as-shot white: the Tint a Temp drag
/// left alone is that white's then, not the wrong one the drag began with, and stays off the photos Auto Sync carries
/// the Temp to. One the drag did set is kept.
#[test]
fn a_decode_that_arrives_in_a_drag_leaves_the_other_number_alone() {
    for tint in [None, Some(-30.0)] {
        let (_dir, mut s, ids, _) = imported(&format!("decoded-{}", tint.is_some()), WRONG);
        s.execute("library.select", &json!({"ids": [ids[1].0]})).unwrap();
        s.execute("develop.wb", &json!({"temp": 3000, "tint": 42})).unwrap();
        s.execute("library.select", &json!({"ids": [ids[0].0, ids[1].0], "active": ids[0].0})).unwrap();
        s.auto_sync = true;
        s.media.file_probe = Some(Arc::new(|_| Err("in use".into())));
        s.execute("develop.beginInteraction", &json!({"label": "Temp"})).unwrap();
        s.execute("develop.set", &json!({"control": "wb.temp", "value": 5500})).unwrap();
        if let Some(tint) = tint {
            s.execute("develop.set", &json!({"control": "wb.tint", "value": tint})).unwrap();
        }
        decoding(&mut s, &Arc::default());
        s.source_now(ids[0], crate::media::SourceLevel::Thumb).unwrap();
        assert_eq!(s.catalog.photo(ids[0]).unwrap().as_shot_wb, Some(RIGHT));
        s.execute("develop.endInteraction", &json!({})).unwrap();
        assert_eq!(wb(&s, ids[0]), (5500.0, tint.unwrap_or(RIGHT.1)));
        assert_eq!(wb(&s, ids[1]), (5500.0, tint.unwrap_or(42.0)));
    }
}

/// The lowest Temp and Tint of the sliders: what the wrong white, below both, is held to.
fn slider_ends() -> (f64, f64) {
    let min = |control: &str| lightcraft_develop::controls::find(control).unwrap().min;
    (min("wb.temp"), min("wb.tint"))
}

/// A number a drag sets is the one it ends with, also at the end of its slider, where the wrong white the drag began with
/// lies too. The number it leaves alone is the photo's as-shot one, and Auto Sync carries only what was set.
#[test]
fn a_drag_keeps_the_numbers_it_sets_at_the_end_of_their_sliders() {
    let (low, green) = slider_ends();
    let temp = json!({"control": "wb.temp", "value": low});
    let tint = json!({"control": "wb.tint", "value": green});
    let (set, wb_json) = ("develop.set", |wb: Value| json!({"settings": {"wb": wb}}));
    // the edits of the drag, and whether they set the Temp and the Tint
    let cases = [
        (vec![(set, temp.clone())], (true, false)),
        (vec![(set, tint.clone())], (false, true)),
        (vec![(set, json!({"values": {"wb.temp": low, "wb.tint": green}}))], (true, true)),
        (vec![(set, temp), (set, tint)], (true, true)),
        (vec![("develop.adjust", json!({"control": "wb.temp", "delta": -60000}))], (true, false)),
        (vec![("develop.adjust", json!({"control": "wb.tint", "delta": -400}))], (false, true)),
        (vec![("develop.wb", json!({"temp": low}))], (true, false)),
        (vec![("develop.wb", json!({"tint": green}))], (false, true)),
        (vec![("develop.merge", wb_json(json!({"temp": low, "scale": "kelvin"})))], (true, false)),
        (vec![("develop.merge", wb_json(json!({"mode": "custom", "temp": low, "tint": green, "scale": "kelvin"})))], (true, true)),
    ];
    for (i, (edits, sets)) in cases.into_iter().enumerate() {
        for auto_sync in [false, true] {
            let (_dir, mut s, ids, _) = imported(&format!("ends{i}-{auto_sync}"), WRONG);
            s.execute("library.select", &json!({"ids": [ids[1].0]})).unwrap();
            s.execute("develop.wb", &json!({"temp": 3000, "tint": 42})).unwrap();
            s.execute("library.select", &json!({"ids": [ids[0].0, ids[1].0], "active": ids[0].0})).unwrap();
            s.auto_sync = auto_sync;
            s.execute("develop.beginInteraction", &json!({"label": "White Balance"})).unwrap();
            for (command, params) in &edits {
                s.execute(command, params).unwrap();
            }
            s.execute("develop.endInteraction", &json!({})).unwrap();
            let ends = |own: (f64, f64), sets: (bool, bool)| (if sets.0 { low } else { own.0 }, if sets.1 { green } else { own.1 });
            assert_eq!(wb(&s, ids[0]), ends(RIGHT, sets), "{edits:?}, Auto Sync {auto_sync}");
            assert_eq!(wb(&s, ids[1]), ends((3000.0, 42.0), (sets.0 && auto_sync, sets.1 && auto_sync)), "{edits:?}, Auto Sync {auto_sync}");
        }
    }
}

/// The same when the right white comes only with a decode, after the edits. White Balance given one number puts the other
/// back to As Shot's, so an earlier edit of that one no longer counts.
#[test]
fn a_decode_in_a_drag_changes_only_the_number_that_was_not_set() {
    let (low, green) = slider_ends();
    let set = |control: &str, value: f64| ("develop.set", json!({"control": control, "value": value}));
    let cases = [
        (vec![set("wb.temp", low)], (low, RIGHT.1)),
        (vec![set("wb.tint", green)], (RIGHT.0, green)),
        (vec![set("wb.tint", green), set("wb.temp", low)], (low, green)),
        (vec![set("wb.tint", green), ("develop.wb", json!({"temp": 5500}))], (5500.0, RIGHT.1)),
        // (a merge holds every slider to its range, the wrong Tint too, without setting it)
        (vec![set("wb.temp", 5500.0), ("develop.merge", json!({"settings": {"light": {"exposure": 1.0}}}))], (5500.0, RIGHT.1)),
    ];
    for (i, (edits, expected)) in cases.into_iter().enumerate() {
        let (_dir, mut s, ids, _) = imported(&format!("decoded-ends{i}"), WRONG);
        s.media.file_probe = Some(Arc::new(|_| Err("in use".into())));
        s.execute("develop.beginInteraction", &json!({"label": "White Balance"})).unwrap();
        for (command, params) in &edits {
            s.execute(command, params).unwrap();
        }
        decoding(&mut s, &Arc::default());
        s.source_now(ids[0], crate::media::SourceLevel::Thumb).unwrap();
        s.execute("develop.endInteraction", &json!({})).unwrap();
        assert_eq!(wb(&s, ids[0]), expected, "{edits:?}");
    }
}

/// The same in a drag that begins on Custom numbers: White Balance given one number takes the other from As Shot there
/// too. The numbers the drag began with stay.
#[test]
fn a_decode_corrects_an_as_shot_number_taken_in_a_drag_from_custom() {
    let wb_command = |p: Value| ("develop.wb", p);
    let cases = [
        (vec![wb_command(json!({"temp": 5500}))], (5500.0, RIGHT.1)),
        (vec![wb_command(json!({"tint": 7}))], (RIGHT.0, 7.0)),
        (vec![wb_command(json!({"temp": 5500})), ("develop.set", json!({"control": "wb.temp", "value": 5600}))], (5600.0, RIGHT.1)),
        (vec![("develop.set", json!({"control": "wb.temp", "value": 5500}))], (5500.0, 42.0)),
    ];
    for (i, (edits, expected)) in cases.into_iter().enumerate() {
        let (_dir, mut s, ids, _) = imported(&format!("from-custom{i}"), WRONG);
        s.media.file_probe = Some(Arc::new(|_| Err("in use".into())));
        for (id, tint) in [(ids[1], 11), (ids[0], 42)] {
            s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
            s.execute("develop.wb", &json!({"temp": 3000, "tint": tint})).unwrap();
        }
        s.execute("library.select", &json!({"ids": [ids[0].0, ids[1].0], "active": ids[0].0})).unwrap();
        s.auto_sync = true;
        s.execute("develop.beginInteraction", &json!({"label": "White Balance"})).unwrap();
        for (command, params) in &edits {
            s.execute(command, params).unwrap();
        }
        decoding(&mut s, &Arc::default());
        s.source_now(ids[0], crate::media::SourceLevel::Thumb).unwrap();
        s.execute("develop.endInteraction", &json!({})).unwrap();
        assert_eq!(wb(&s, ids[0]), expected, "{edits:?}");
        let carried = (expected.0, if expected.1 == 42.0 { 11.0 } else { expected.1 });
        assert_eq!(wb(&s, ids[1]), carried, "{edits:?}: Auto Sync carries what changed");
    }
}

/// What a drag set doesn't count in the next one: after a cancelled drag of the same photo, nor after one of another.
#[test]
fn a_drag_starts_with_no_number_set() {
    let (_, green) = slider_ends();
    for other_photo in [false, true] {
        let (_dir, mut s, ids, _) = imported(&format!("next-{other_photo}"), WRONG);
        s.media.file_probe = Some(Arc::new(|_| Err("in use".into())));
        s.execute("library.select", &json!({"ids": [ids[usize::from(other_photo)].0]})).unwrap();
        s.execute("develop.beginInteraction", &json!({"label": "Tint"})).unwrap();
        s.execute("develop.set", &json!({"control": "wb.tint", "value": green})).unwrap();
        if other_photo {
            s.execute("library.select", &json!({"ids": [ids[0].0]})).unwrap();
        } else {
            s.execute("develop.cancelInteraction", &json!({})).unwrap();
        }
        s.execute("develop.beginInteraction", &json!({"label": "Temp"})).unwrap();
        s.execute("develop.set", &json!({"control": "wb.temp", "value": 5500})).unwrap();
        decoding(&mut s, &Arc::default());
        s.source_now(ids[0], crate::media::SourceLevel::Thumb).unwrap();
        s.execute("develop.endInteraction", &json!({})).unwrap();
        assert_eq!(wb(&s, ids[0]), (5500.0, RIGHT.1), "other photo first: {other_photo}");
    }
}

/// Auto reads each photo's pixels, which bring its as-shot white: its header isn't read beside them, also when settings
/// name a number with Auto. An edit that leaves the photos on As Shot, or that sets a number of their Auto, decodes
/// nothing and reads the header.
#[test]
fn auto_white_balance_reads_the_file_once() {
    let settings = json!({"wb": {"mode": "auto", "temp": 5500.0, "scale": "kelvin"}});
    let preset = lightcraft_develop::Preset {
        id: "user.auto".into(),
        name: "Auto".into(),
        group: "User".into(),
        settings: settings.clone(),
        builtin: false,
        favorite: false,
    };
    // (below half amount a preset's Auto doesn't apply)
    let cases = [
        ("develop.wb", json!({"mode": "auto"}), true),
        ("develop.merge", json!({"settings": settings}), true),
        ("preset.apply", json!({}), true),
        ("preset.apply", json!({"amount": 25}), false),
    ];
    for (i, (command, mut params, auto)) in cases.into_iter().enumerate() {
        let (_dir, mut s, ids, headers) = imported(&format!("auto{i}"), WRONG);
        let loads = Arc::new(AtomicUsize::new(0));
        decoding(&mut s, &loads);
        s.execute("library.select", &json!({"ids": [ids[0].0, ids[1].0], "active": ids[0].0})).unwrap();
        s.auto_sync = true;
        if command == "preset.apply" {
            s.add_presets(vec![preset.clone()]);
            params["id"] = json!(s.presets.last().unwrap().id);
        }
        s.execute(command, &params).unwrap();
        let reads = (headers.load(Ordering::Relaxed), loads.load(Ordering::Relaxed));
        assert_eq!(reads, if auto { (0, 2) } else { (2, 0) }, "{command} {params}: one read of each photo");
        for &id in &ids {
            assert_eq!(s.catalog.photo(id).unwrap().as_shot_wb, Some(RIGHT), "{command} {params}");
            assert_eq!(s.develop_of(id).unwrap().wb.mode == lightcraft_develop::WbMode::Auto, auto, "{command} {params}");
        }
        if auto {
            s.auto_sync = false;
            s.catalog.apply(lightcraft_catalog::Op::SetAsShotWb { id: ids[0], wb: Some(WRONG) }).unwrap();
            s.execute("develop.merge", &json!({"settings": {"wb": {"temp": 5600.0, "scale": "kelvin"}}})).unwrap();
            assert_eq!(headers.load(Ordering::Relaxed), 1, "{command} {params}: then a number of its Auto");
        }
    }
}

/// An edit's read doesn't wait for the memory background work holds.
#[test]
fn the_read_does_not_wait_for_background_work() {
    let dir = TestDir::new("as-shot-recheck-gate");
    let path = dir.join("a.dng");
    std::fs::write(&path, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    let held = crate::memory::work_gate().acquire_urgent(usize::MAX);
    let (tx, rx) = std::sync::mpsc::channel();
    let file = path.to_string_lossy().into_owned();
    let reader = std::thread::spawn(move || {
        let (_, probe) = crate::files::fs_hooks();
        let _ = tx.send(crate::memory::urgently(|| probe(&file)).is_ok());
    });
    let read = rx.recv_timeout(std::time::Duration::from_secs(20));
    drop(held);
    reader.join().unwrap();
    assert_eq!(read, Ok(true));
}

/// A plausible value stays the catalog's until a decode, and its file isn't read; nor is an online-only file. One that
/// can't be read keeps its value, and is read again by the next edit.
#[test]
fn other_photos_are_not_read_and_an_unreadable_one_is_still_edited() {
    let set = json!({"control": "wb.temp", "value": 5500});
    let (_dir, mut s, ids, reads) = imported("plausible", (5200.0, 3.0));
    s.execute("develop.set", &set).unwrap();
    assert_eq!((wb(&s, ids[0]), reads.load(Ordering::Relaxed)), ((5500.0, 3.0), 0));

    let (_dir, mut s, ids, reads) = imported("online-only", WRONG);
    s.media.online_only = |_| true;
    s.execute("develop.set", &set).unwrap();
    assert_eq!((wb(&s, ids[0]).0, reads.load(Ordering::Relaxed)), (5500.0, 0));

    let (_dir, mut s, ids, reads) = imported("unreadable", WRONG);
    s.media.file_probe = Some(Arc::new(|_| Err("offline".into())));
    s.execute("develop.set", &set).unwrap();
    assert_eq!(wb(&s, ids[0]).0, 5500.0);
    assert_eq!(s.catalog.photo(ids[0]).unwrap().as_shot_wb, Some(WRONG));
    probing(&mut s, RIGHT, &reads);
    s.execute("develop.set", &set).unwrap();
    assert_eq!(s.catalog.photo(ids[0]).unwrap().as_shot_wb, Some(RIGHT));
}
