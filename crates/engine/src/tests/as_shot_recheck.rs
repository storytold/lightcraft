//! White balance commands on a raw whose stored as-shot white balance an earlier build got wrong (issue #6754).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use lightcraft_catalog::{MediaKind, PhotoId};
use serde_json::{Value, json};

use crate::Session;

/// What an earlier build stored for a downsized Sony raw.
const WRONG: (f64, f64) = (1691.0, -190.0);
const RIGHT: (f64, f64) = (4500.0, 20.0);

/// A session whose files probe as raws edited in Kelvin and shot at `white`; `reads` counts the probes.
fn probing(s: &mut Session, white: (f64, f64), reads: &Arc<AtomicUsize>) {
    let reads = reads.clone();
    s.media.file_probe = Some(Arc::new(move |_| {
        reads.fetch_add(1, Ordering::Relaxed);
        Ok(crate::media::ProbeInfo {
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
/// [`RIGHT`] now.
fn imported(tag: &str, stored: (f64, f64)) -> (Session, Vec<PhotoId>, Arc<AtomicUsize>) {
    let dir = std::env::temp_dir().join(format!("lc-as-shot-recheck-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let paths: Vec<String> = ["a.dng", "b.dng"].iter().map(|n| dir.join(n).to_string_lossy().into_owned()).collect();
    for (i, p) in paths.iter().enumerate() {
        std::fs::write(p, [i as u8; 16]).unwrap();
    }
    let mut s = Session::new().with_fs();
    let reads = Arc::new(AtomicUsize::new(0));
    probing(&mut s, stored, &reads);
    s.execute("library.import", &json!({"paths": paths})).unwrap();
    let ids: Vec<PhotoId> = s.catalog.photos().map(|p| p.id).collect();
    assert_eq!(ids.len(), 2);
    s.execute("library.select", &json!({"ids": [ids[0].0]})).unwrap();
    probing(&mut s, RIGHT, &reads);
    reads.store(0, Ordering::Relaxed);
    (s, ids, reads)
}

fn wb(s: &Session, id: PhotoId) -> (f64, f64) {
    let d = s.develop_of(id).unwrap();
    (d.wb.temp, d.wb.tint)
}

#[test]
fn an_edit_of_one_white_balance_number_starts_from_the_white_the_file_has_now() {
    let preset = lightcraft_develop::Preset {
        id: "user.warm".into(),
        name: "Warm".into(),
        group: "User".into(),
        settings: json!({"wb": {"temp": 5500.0, "scale": "kelvin"}}),
        builtin: false,
        favorite: false,
    };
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
        let (mut s, ids, reads) = imported(&format!("cmd{i}"), WRONG);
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

/// A scale once recorded for the file, which its camera has by itself now, doesn't stop the value from being read.
#[test]
fn a_recorded_scale_that_is_no_longer_needed_keeps_the_new_white() {
    let (mut s, ids, _) = imported("scale", WRONG);
    s.catalog.apply(lightcraft_catalog::Op::SetSourceWb { id: ids[0], wb: Some(WRONG), relative: Some(false) }).unwrap();
    s.execute("develop.set", &json!({"control": "wb.temp", "value": 5500})).unwrap();
    assert_eq!(wb(&s, ids[0]), (5500.0, RIGHT.1));
}

#[test]
fn auto_sync_starts_each_photo_from_its_own_white() {
    let (mut s, ids, _) = imported("sync", WRONG);
    s.execute("library.select", &json!({"ids": [ids[0].0, ids[1].0]})).unwrap();
    s.auto_sync = true;
    s.execute("develop.set", &json!({"control": "wb.temp", "value": 5500})).unwrap();
    for id in ids {
        assert_eq!(wb(&s, id), (5500.0, RIGHT.1));
    }
}

/// A plausible value stays the catalog's until a decode, and its file isn't read; nor is an online-only file. One that
/// can't be read keeps its value, and is read again by the next edit.
#[test]
fn other_photos_are_not_read_and_an_unreadable_one_is_still_edited() {
    let set = json!({"control": "wb.temp", "value": 5500});
    let (mut s, ids, reads) = imported("plausible", (5200.0, 3.0));
    s.execute("develop.set", &set).unwrap();
    assert_eq!((wb(&s, ids[0]), reads.load(Ordering::Relaxed)), ((5500.0, 3.0), 0));

    let (mut s, ids, reads) = imported("online-only", WRONG);
    s.media.online_only = |_| true;
    s.execute("develop.set", &set).unwrap();
    assert_eq!((wb(&s, ids[0]).0, reads.load(Ordering::Relaxed)), (5500.0, 0));

    let (mut s, ids, reads) = imported("unreadable", WRONG);
    s.media.file_probe = Some(Arc::new(|_| Err("offline".into())));
    s.execute("develop.set", &set).unwrap();
    assert_eq!(wb(&s, ids[0]).0, 5500.0);
    assert_eq!(s.catalog.photo(ids[0]).unwrap().as_shot_wb, Some(WRONG));
    probing(&mut s, RIGHT, &reads);
    s.execute("develop.set", &set).unwrap();
    assert_eq!(s.catalog.photo(ids[0]).unwrap().as_shot_wb, Some(RIGHT));
}
