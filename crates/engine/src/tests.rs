use serde_json::{Value, json};

use crate::{Selection, Session, command_specs};

#[cfg(feature = "denoise")]
mod aidefringe;
mod album_folder_source;
mod album_loops;
mod album_missing;
mod album_order;
mod album_remove;
mod albums_local;
mod autosync_wb;
mod batch_sidebar;
mod bursts;
mod camera_looks;
mod color;
mod constrain_crop;
mod crop_angle;
mod crop_aspect;
mod crop_aspects;
mod crop_wrong_size;
mod cube_browser_bench;
mod cube_profiles;
mod custom_order;
mod dcp;
mod dcp_corpus;
pub(crate) mod denoise;
mod export;
mod export_update;
mod face_models;
#[cfg(not(target_arch = "wasm32"))]
pub(super) mod face_recognize;
#[cfg(not(target_arch = "wasm32"))]
mod face_tiles;
mod filesystem_history;
mod film_defects;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod focus_scan;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod folder_metadata;
mod folders;
mod forget_local;
mod fuji;
mod grading_wheel;
mod history_cursor;
mod hold_view;
mod ids_params;
#[cfg(not(target_arch = "wasm32"))]
mod immich;
mod import;
mod import_move;
mod interaction;
mod invalidation;
mod keyword_list;
mod lens_choice;
mod lens_refresh;
mod libops;
mod library;
mod lightroom_folder;
mod lightroom_history;
mod location;
pub(crate) mod look_profiles;
mod map;
mod mask_effects;
mod mask_geometry;
mod mask_limit;
mod mask_mixer;
mod merge;
mod move_to_share;
mod negative;
#[cfg(unix)]
mod opened_folder;
#[cfg(not(target_arch = "wasm32"))]
mod orf_adoption;
mod organize;
mod persist;
mod prefs;
mod preset_groups;
mod preset_ids;
mod presets_scale;
mod preview_prep;
mod print;
mod process;
mod recently_deleted;
mod recheck;
#[cfg(windows)]
mod recycle_bin;
mod relocate;
mod saved_locations;
mod segment;
mod settings_files;
mod shelved_folder;
mod slide;
mod slideshow_export;
#[cfg(not(target_arch = "wasm32"))]
mod slow_drive;
#[cfg(not(target_arch = "wasm32"))]
mod smart_interpretation;
mod spots;
mod sync;
mod task_queue;
mod tracklog;
mod trash;
mod vectorscope;
mod view_follow;
mod view_reconcile;
mod waveform;
mod wb_selector;
pub(super) mod xmp;

pub(crate) struct TestDir(std::path::PathBuf);

impl TestDir {
    pub(crate) fn new(tag: &str) -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let serial = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("lc-{tag}-{}-{serial}", std::process::id()));
            match std::fs::create_dir(&dir) {
                Ok(()) => return Self(dir),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("could not create test directory {}: {e}", dir.display()),
            }
        }
    }
}

impl std::ops::Deref for TestDir {
    type Target = std::path::Path;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn demo() -> Session {
    Session::with_demo()
}

/// Sync with only the active photo selected, Paste from Previous onto just the previous photo, and
/// Paste given no photos (`ids: []`) have no photo to change: they add no undo step, so they don't
/// wipe the redo history and the next Cmd+Z undoes the last real edit.
#[test]
fn sync_and_paste_with_nothing_to_change_keep_the_redo_history() {
    let mut s = demo();
    let ids: Vec<_> = s.visible().iter().copied().take(2).collect();
    s.execute("library.select", &json!({"ids": [ids[0].0]})).unwrap();
    s.execute("library.select", &json!({"ids": [ids[1].0]})).unwrap();
    assert_eq!(s.previous_active, Some(ids[0]));
    s.execute("develop.set", &json!({"values": {"light.exposure": 0.75}})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(!s.redo.is_empty());
    s.execute("develop.copy", &json!({})).unwrap();
    let undo_len = s.undo.len();
    for (cmd, params) in [("develop.sync", json!({})), ("develop.pastePrevious", json!({"ids": [ids[0].0]})), ("develop.paste", json!({"ids": []}))] {
        let r = s.execute(cmd, &params).unwrap();
        assert_eq!(r["changed"], 0, "{cmd}: {r}");
        assert_eq!((s.undo.len(), s.redo.is_empty()), (undo_len, false), "{cmd} added an empty undo step and cleared redo");
    }
}

#[test]
fn nested_catalog_operations_invalidate_sources_after_success_and_on_undo_redo() {
    use crate::media::SourceLevel;
    use lightcraft_catalog::{Op, PhotoId};
    let mut s = demo();
    let id = s.active().unwrap();
    let image = std::sync::Arc::new(lightcraft_raster::Rgb32f::new(1, 1));
    let cache = |s: &mut Session| {
        for level in [SourceLevel::Thumb, SourceLevel::Preview, SourceLevel::Full] {
            s.media.insert(id, level, image.clone());
        }
    };
    cache(&mut s);
    // An invalid operation must not throw away usable sources.
    assert!(s.apply_catalog(Op::Batch { ops: vec![Op::RemovePhoto { id }, Op::RemovePhoto { id: PhotoId(u64::MAX) }] }).is_err());
    assert!(s.catalog.photo(id).is_some(), "the failed batch restores the removed photo");
    for level in [SourceLevel::Thumb, SourceLevel::Preview, SourceLevel::Full] {
        assert!(s.media.has_source(id, level), "the failed batch keeps usable sources");
    }
    s.commit("Remove", Op::Batch { ops: vec![Op::Batch { ops: vec![Op::RemovePhoto { id }] }] }).unwrap();
    for level in [SourceLevel::Thumb, SourceLevel::Preview, SourceLevel::Full] {
        assert!(!s.media.has_source(id, level));
    }
    cache(&mut s);
    s.undo_step().unwrap();
    assert!(s.catalog.photo(id).is_some());
    assert!(!s.media.has_source(id, SourceLevel::Full), "undo AddPhoto must invalidate the source too");
    cache(&mut s);
    s.redo_step().unwrap();
    assert!(s.catalog.photo(id).is_none());
    assert!(!s.media.has_source(id, SourceLevel::Full));
}

fn active_dev(s: &Session) -> lightcraft_develop::DevelopSettings {
    (*s.develop_of(s.active().unwrap()).unwrap()).clone()
}

#[test]
fn changing_one_wb_control_resolves_as_shot_without_stale_tint() {
    use lightcraft_catalog::{Photo, PhotoId, Source};
    use lightcraft_develop::{DevelopSettings, WbMode};
    for format in ["ARW", "NEF", "NRW", "RAF", "CR2", "PEF", "ORF"] {
        let mut s = demo();
        let id = PhotoId(100);
        let name = format!("synthetic.{format}");
        let mut p = Photo::new(id, Source::File { path: name.clone() }, &name, format, 16, 16, "");
        // A catalog made by the old generic-matrix Kelvin inference.
        p.as_shot_wb = Some((6829.0, -127.0));
        p.develop = std::sync::Arc::new(DevelopSettings::for_raw(6829.0, -127.0));
        s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
        s.execute("library.select", &json!({"ids": [100], "active": 100})).unwrap();
        s.execute("develop.set", &json!({"control": "wb.temp", "value": 8000})).unwrap();
        let d = active_dev(&s);
        assert_eq!(d.wb.mode, WbMode::Custom);
        assert_eq!(d.wb.temp, 8000.0);
        assert_eq!(d.wb.tint, 0.0, "{format}: untouched tint comes from the current as-shot reference");
        s.execute("develop.wb", &json!({"mode": "asShot"})).unwrap();
        s.execute("develop.set", &json!({"control": "wb.tint", "value": 10})).unwrap();
        assert_eq!(active_dev(&s).wb.temp, 6500.0, "{format}");
        s.execute("develop.reset", &json!({})).unwrap();
        assert_eq!((active_dev(&s).wb.temp, active_dev(&s).wb.tint), (6500.0, 0.0), "{format}");
    }
}

/// Reset Edits on a raw goes back to its import defaults, capture sharpening and colour noise
/// reduction included (#763: reset left both at 0 while import sets 40 / 25); a rendered file
/// keeps none.
#[test]
fn reset_edits_restores_a_raws_import_defaults() {
    use lightcraft_catalog::{Photo, PhotoId, Source};
    use lightcraft_develop::DevelopSettings;
    let mut s = demo();
    for (id, format, raw) in [(200u64, "NEF", true), (201, "JPG", false)] {
        let name = format!("p{id}.{format}");
        let mut p = Photo::new(PhotoId(id), Source::File { path: name.clone() }, &name, format, 16, 16, "");
        if raw {
            p.as_shot_wb = Some((5200.0, 4.0));
            p.develop = std::sync::Arc::new(DevelopSettings::for_raw(5200.0, 4.0));
        }
        s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    for (id, want) in [(200, (40.0, 25.0)), (201, (0.0, 0.0))] {
        s.execute("library.select", &json!({"ids": [id], "active": id})).unwrap();
        s.execute("develop.set", &json!({"control": "detail.sharpenAmount", "value": 90})).unwrap();
        s.execute("develop.set", &json!({"control": "detail.nrColor", "value": 70})).unwrap();
        s.execute("develop.reset", &json!({})).unwrap();
        let d = active_dev(&s);
        assert_eq!((d.detail.sharpen_amount, d.detail.nr_color), want, "photo {id}");
    }
}

#[test]
fn infrared_is_an_undoable_choice_for_one_fitted_raw_even_with_auto_sync() {
    use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
    let mut s = Session::new();
    for (id, format) in [(1, "ARW"), (2, "ARW"), (3, "DNG"), (4, "JPEG")] {
        let name = format!("frame-{id}.{format}");
        let mut photo = Photo::new(PhotoId(id), Source::File { path: name.clone() }, &name, format, 16, 16, "");
        if format != "JPEG" {
            photo.kind = MediaKind::Raw;
        }
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    s.execute("library.select", &json!({"ids":[1,2], "active":1})).unwrap();
    s.execute("develop.autoSync", &json!({"on":true})).unwrap();
    let original = active_dev(&s);
    assert!(original.to_json().get("infrared").is_none());
    assert!(s.execute("develop.infrared", &json!({"enabled":"yes"})).is_err());
    s.execute("develop.infrared", &json!({"enabled":true})).unwrap();
    assert_eq!(s.execute("develop.get", &json!({})).unwrap()["infrared"], true);
    assert!(!s.develop_of(PhotoId(2)).unwrap().infrared);
    let saved = active_dev(&s).to_json();
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(active_dev(&s), original);
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(active_dev(&s).to_json(), saved);
    s.execute("develop.reset", &json!({})).unwrap();
    assert!(!active_dev(&s).infrared);
    for id in [3, 4] {
        s.execute("library.select", &json!({"ids":[id]})).unwrap();
        assert!(s.execute("develop.infrared", &json!({"enabled":true})).is_err());
        assert!(s.execute("develop.merge", &json!({"settings":{"infrared":true}})).is_err());
        assert!(!active_dev(&s).infrared);
    }
}

#[test]
fn an_imported_camera_profile_turns_the_stored_infrared_choice_off_everywhere() {
    use lightcraft_catalog::{MediaKind, Photo, PhotoId, Source};
    let mut photo = Photo::new(PhotoId(1), Source::File { path: "frame.arw".into() }, "frame.arw", "ARW", 16, 16, "");
    photo.kind = MediaKind::Raw;
    std::sync::Arc::make_mut(&mut photo.develop).infrared = true;
    assert!(crate::media::uses_infrared(&photo, &photo.develop));
    let key = crate::media::decoder_key(&photo);
    assert_ne!(key, 0);
    std::sync::Arc::make_mut(&mut photo.develop).profile.id = "dcp:imported".into();
    assert!(photo.develop.infrared, "the choice stays stored");
    assert!(!crate::media::uses_infrared(&photo, &photo.develop));
    assert_eq!(crate::media::decoder_key(&photo), 0);
    std::sync::Arc::make_mut(&mut photo.develop).profile.id = String::new();
    assert!(crate::media::uses_infrared(&photo, &photo.develop));
    assert_eq!(crate::media::decoder_key(&photo), key);
}

#[test]
fn changing_infrared_remeasures_auto_white_balance() {
    use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
    use lightcraft_develop::WbMode;
    use std::sync::Arc;

    let mut s = Session::new();
    let id = PhotoId(1);
    let mut photo = Photo::new(id, Source::File { path: "frame.arw".into() }, "frame.arw", "ARW", 48, 32, "");
    photo.kind = MediaKind::Raw;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    s.media.file_loader = Some(Arc::new(|_, _, with| {
        let warm = if with.infrared { 1.4 } else { 1.0 };
        let image = lightcraft_raster::Rgb32f::from_fn(48, 32, |x, _| {
            let v = 0.1 + 0.6 * x as f32 / 48.0;
            [v * warm, v, v / warm]
        });
        let info = lightcraft_pipeline::SourceInfo { raw: true, relative_wb: true, as_shot_temp: 6500.0, ..Default::default() };
        Ok((image, info))
    }));
    s.execute("library.select", &json!({"ids":[id]})).unwrap();
    s.execute("develop.merge", &json!({"settings":{"wb":{"mode":"auto"}}})).unwrap();
    let stock_wb = active_dev(&s).wb;

    s.execute("develop.infrared", &json!({"enabled":true})).unwrap();
    let infrared_wb = active_dev(&s).wb;
    assert_eq!(infrared_wb.mode, WbMode::Auto);
    assert_ne!(infrared_wb, stock_wb);

    s.execute("develop.merge", &json!({"settings":{"infrared":false}})).unwrap();
    assert_eq!(active_dev(&s).wb, stock_wb);
    let patch = json!({"settings":{"infrared":true, "wb":{"temp":stock_wb.temp, "tint":stock_wb.tint}}});
    s.execute("develop.merge", &patch).unwrap();
    assert_eq!(active_dev(&s).wb, infrared_wb);
}

#[test]
fn demo_library_loads() {
    let mut s = demo();
    assert_eq!(s.visible().len(), 24);
    assert!(s.active().is_some());
    let st = s.execute("catalog.stats", &json!({})).unwrap();
    assert_eq!(st["photos"], 24);
    let albums = s.execute("albums.list", &json!({})).unwrap();
    assert!(albums.as_array().unwrap().iter().any(|a| a["folder"] == true));
}

#[test]
fn rating_rejects_fractional_values() {
    let mut s = demo();
    let id = s.active().unwrap();
    for bad in [5.9, -0.9, 0.5] {
        let err = s.execute("photo.rate", &json!({"rating": bad})).unwrap_err();
        assert!(matches!(&err, crate::EngineError::BadParams { cmd, .. } if cmd == "photo.rate"), "{bad}: {err}");
        assert_eq!(s.catalog.photo(id).unwrap().rating, 0, "{bad} changed the rating");
    }
    s.execute("photo.rate", &json!({"rating": 5.0})).unwrap();
    s.execute("photo.rate", &json!({"rating": 3})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().rating, 3);
}

#[test]
fn rating_flag_undo_redo() {
    let mut s = demo();
    let id = s.active().unwrap();
    s.execute("photo.rate", &json!({"rating": 5})).unwrap();
    s.execute("photo.flag", &json!({"flag": "reject"})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().rating, 5);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_ne!(s.catalog.photo(id).unwrap().flag, lightcraft_catalog::Flag::Reject);
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().flag, lightcraft_catalog::Flag::Reject);
    assert!(s.execute("photo.rate", &json!({"rating": 7})).is_err());
}

#[test]
fn develop_set_and_interaction_coalesces() {
    let mut s = demo();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5})).unwrap();
    assert_eq!(active_dev(&s).light.exposure, 0.5);
    let undo_before = s.undo.len();
    s.execute("develop.beginInteraction", &json!({"label": "Exposure"})).unwrap();
    for v in [0.6, 0.8, 1.2] {
        s.execute("develop.set", &json!({"control": "light.exposure", "value": v})).unwrap();
    }
    s.execute("develop.endInteraction", &json!({})).unwrap();
    assert_eq!(s.undo.len(), undo_before + 1, "a drag is one undo step");
    assert_eq!(active_dev(&s).light.exposure, 1.2);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(active_dev(&s).light.exposure, 0.5);
    // unknown control and bad values are rejected
    assert!(s.execute("develop.set", &json!({"control": "nope", "value": 1})).is_err());
    assert!(s.execute("develop.set", &json!({"values": {"light.contrast": "x"}})).is_err());
    // clamped
    s.execute("develop.set", &json!({"values": {"light.contrast": 500}})).unwrap();
    assert_eq!(active_dev(&s).light.contrast, 100.0);
}

#[test]
fn a_new_interaction_over_a_held_one_is_told_apart_by_its_serial() {
    let mut s = demo();
    assert_eq!(s.interaction_serial(), None);
    s.begin_interaction("Crop").unwrap();
    let first = s.interaction_serial().expect("running");
    s.begin_interaction("Other").unwrap();
    let second = s.interaction_serial().expect("running");
    assert_ne!(first, second, "the replacement is not the interaction the first client began");
    s.end_interaction().unwrap();
    assert_eq!(s.interaction_serial(), None);
    s.begin_interaction("Crop").unwrap();
    assert_ne!(s.interaction_serial(), Some(second), "and a later one is another again");
}

#[test]
fn copy_paste_sync_presets() {
    let mut s = demo();
    let vis = s.visible_cloned();
    s.execute("develop.set", &json!({"values": {"effects.clarity": 30, "light.shadows": 20}})).unwrap();
    s.execute("develop.copy", &json!({})).unwrap();
    s.execute("library.select", &json!({"ids": [vis[1].0, vis[2].0]})).unwrap();
    s.execute("develop.paste", &json!({})).unwrap();
    assert_eq!(s.develop_of(vis[2]).unwrap().effects.clarity, 30.0);
    s.execute("preset.apply", &json!({"id": "lc.bw-high-contrast", "amount": 100})).unwrap();
    assert_eq!(s.develop_of(vis[1]).unwrap().treatment, lightcraft_develop::Treatment::Bw);
    let r = s.execute("preset.create", &json!({"name": "Mine", "groups": ["light", "effects"]})).unwrap();
    assert!(r["id"].as_str().unwrap().starts_with("user."));
    assert!(s.execute("preset.delete", &json!({"id": "lc.moody"})).is_err());
}

#[test]
fn albums_crud() {
    let mut s = demo();
    let f = s.execute("album.create", &json!({"name": "Trips", "folder": true})).unwrap()["id"].as_u64().unwrap();
    let a = s.execute("album.create", &json!({"name": "Best", "parent": f, "addSelected": true})).unwrap()["id"].as_u64().unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": a})).unwrap();
    assert_eq!(s.visible().len(), 1);
    s.execute("album.rename", &json!({"id": a, "name": "Best of"})).unwrap();
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    s.execute("library.selectAll", &json!({})).unwrap();
    s.execute("album.addPhotos", &json!({"id": a})).unwrap();
    assert_eq!(s.catalog.album(lightcraft_catalog::AlbumId(a)).unwrap().photos.len(), 24);
    s.execute("album.delete", &json!({"id": f})).unwrap();
    assert!(s.catalog.album(lightcraft_catalog::AlbumId(a)).is_none());
    assert!(s.catalog.album(lightcraft_catalog::AlbumId(f)).is_none());
    assert_eq!(s.catalog.photos().count(), 24, "album deletion keeps the photos");
}

/// Given an album and a folder, when something is created inside each, then only the folder
/// accepts it: the sidebar only lists children of folders, so a child of a plain album would
/// be invisible.
#[test]
fn albums_and_smart_albums_are_created_only_inside_folders() {
    let mut s = demo();
    let folder = s.execute("album.create", &json!({"name": "Trips", "folder": true})).unwrap()["id"].as_u64().unwrap();
    let album = s.execute("album.create", &json!({"name": "Best", "parent": folder})).unwrap()["id"].as_u64().unwrap();
    for (cmd, params) in [
        ("album.create", json!({"name": "Nested", "parent": album})),
        ("album.create", json!({"name": "Nested", "folder": true, "parent": album})),
        ("album.createSmart", json!({"name": "Nested", "parent": album})),
        ("album.create", json!({"name": "Nested", "parent": 987_654})),
    ] {
        assert!(s.execute(cmd, &params).is_err(), "{cmd} {params} must be refused");
    }
    let n = s.catalog.albums().count();
    let sub = s.execute("album.create", &json!({"name": "Sub", "folder": true, "parent": folder})).unwrap()["id"].as_u64().unwrap();
    let smart = s.execute("album.createSmart", &json!({"name": "Rated", "parent": sub})).unwrap()["id"].as_u64().unwrap();
    assert_eq!(s.catalog.albums().count(), n + 2);
    assert_eq!(s.catalog.album(lightcraft_catalog::AlbumId(smart)).unwrap().parent, Some(lightcraft_catalog::AlbumId(sub)));
}

#[test]
fn filters_and_delete_restore() {
    let mut s = demo();
    s.execute("library.filter", &json!({"rating": 4})).unwrap();
    let n = s.visible().len();
    assert!(n > 0 && n < 24);
    s.execute("library.clearFilter", &json!({})).unwrap();
    s.execute("photo.delete", &json!({})).unwrap();
    assert_eq!(s.visible().len(), 23);
    s.execute("library.source", &json!({"kind": "recentlyDeleted"})).unwrap();
    assert_eq!(s.visible().len(), 1);
    s.execute("photo.restore", &json!({})).unwrap();
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    assert_eq!(s.visible().len(), 24);
}

#[test]
fn deleting_photos_selects_a_neighbour_in_the_current_view() {
    for params in [json!({}), json!({"key": "fileName", "ascending": false}), json!({"key": "random", "seed": 123})] {
        for at_end in [false, true] {
            let mut s = demo();
            s.execute("library.sort", &params).unwrap();
            s.execute("library.filter", &json!({"rating": 2})).unwrap();
            let visible = s.visible_cloned();
            assert!(visible.len() > 5);
            let at = if at_end { visible.len() - 2 } else { visible.len() / 2 };
            let deleted = &visible[at..at + 2];
            s.execute("library.select", &json!({"ids": deleted, "active": deleted[0]})).unwrap();
            s.execute("photo.delete", &json!({})).unwrap();
            let expected = if at_end { visible[at - 1] } else { visible[at + 2] };
            assert_eq!(s.selection, Selection::single(expected), "sort {params}, end {at_end}");
            assert!(deleted.iter().all(|id| s.catalog.photo(*id).unwrap().deleted));
            s.execute("edit.undo", &json!({})).unwrap();
            assert!(deleted.iter().all(|id| !s.catalog.photo(*id).unwrap().deleted));
            s.execute("edit.redo", &json!({})).unwrap();
            assert!(deleted.iter().all(|id| s.catalog.photo(*id).unwrap().deleted));
        }
    }
    let mut s = demo();
    s.execute("library.selectAll", &json!({})).unwrap();
    s.execute("photo.delete", &json!({})).unwrap();
    assert!(s.visible().is_empty());
    assert_eq!(s.selection, Selection::default());
}

#[test]
fn deleting_explicit_targets_keeps_the_surviving_selection() {
    let mut s = demo();
    let visible = s.visible_cloned();
    s.execute("library.select", &json!({"ids": [visible[8], visible[9]], "active": visible[9]})).unwrap();
    let before = s.selection.clone();
    s.execute("photo.delete", &json!({"ids": [visible[3]]})).unwrap();
    assert_eq!(s.selection, before, "deleting an unselected photo doesn't change selection");
    s.execute("photo.delete", &json!({"ids": [visible[9]]})).unwrap();
    assert_eq!(s.selection, Selection::single(visible[8]), "partial deletion retains a selected survivor");
}

#[test]
fn photo_commands_accept_named_ids_without_a_selection() {
    use lightcraft_catalog::Flag;

    let mut s = demo();
    let ids = s.visible_cloned();
    let rated = ids[0];
    let edited = ids[1];
    let restored = ids[2];
    let picked = ids[3];
    let rotated = ids[4];
    s.selection = Selection::default();

    assert!(matches!(s.execute("photo.rate", &json!({"rating": 3})), Err(crate::EngineError::Disabled(..))));
    s.execute("photo.rate", &json!({"ids": [rated.0], "rating": 3})).unwrap();
    assert_eq!(s.catalog.photo(rated).unwrap().rating, 3);
    s.execute("photo.setMeta", &json!({"ids": [edited.0], "title": "Named target"})).unwrap();
    assert_eq!(s.catalog.photo(edited).unwrap().meta.title, "Named target");
    s.execute("photo.pick", &json!({"ids": [picked.0]})).unwrap();
    assert_eq!(s.catalog.photo(picked).unwrap().flag, Flag::Pick);
    let orientation = s.develop_of(rotated).unwrap().orientation;
    s.execute("photo.rotateLeft", &json!({"ids": [rotated.0]})).unwrap();
    assert_ne!(s.develop_of(rotated).unwrap().orientation, orientation);

    s.execute("photo.delete", &json!({"ids": [restored.0]})).unwrap();
    s.selection = Selection::default();
    s.execute("photo.restore", &json!({"ids": [restored.0]})).unwrap();
    assert!(!s.catalog.photo(restored).unwrap().deleted);
}

#[test]
fn editing_info_of_named_photos_needs_no_selection() {
    let mut s = demo();
    let first = s.visible_cloned()[0];
    // (what Select by leaves when nothing matches)
    s.selection = Selection::default();
    s.execute("photo.setMeta", &json!({"ids": [first], "caption": "Evening"})).unwrap();
    assert_eq!(s.catalog.photo(first).unwrap().meta.caption, "Evening");
    // photos that are gone change nothing and leave no empty undo step
    let undo = s.undo.len();
    assert_eq!(s.execute("photo.setMeta", &json!({"ids": [999_999], "caption": "Gone"})).unwrap()["changed"], 0);
    assert_eq!(s.undo.len(), undo);
    // without photos named it still acts on the selection, and there is none
    assert!(s.execute("photo.setMeta", &json!({"caption": "Nowhere"})).is_err());
    assert!(s.execute("photo.setMeta", &json!({"ids": [], "caption": "Nowhere"})).is_err());
}

#[test]
fn permanently_deleting_photos_selects_a_neighbour_in_recently_deleted() {
    for params in [json!({}), json!({"key": "fileName", "ascending": false}), json!({"key": "random", "seed": 123})] {
        for at_end in [false, true] {
            let mut s = demo();
            s.execute("library.selectAll", &json!({})).unwrap();
            s.execute("photo.delete", &json!({})).unwrap();
            s.execute("library.source", &json!({"kind": "recentlyDeleted"})).unwrap();
            s.execute("library.sort", &params).unwrap();
            s.execute("library.filter", &json!({"rating": 2})).unwrap();
            let visible = s.visible_cloned();
            assert!(visible.len() > 5);
            let at = if at_end { visible.len() - 2 } else { visible.len() / 2 };
            let deleted = &visible[at..at + 2];
            s.execute("library.select", &json!({"ids": deleted, "active": deleted[0]})).unwrap();
            let snapshot = s.catalog.to_snapshot();
            let undo_len = s.undo.len();
            let r = s.execute("photo.deletePermanently", &json!({})).unwrap();
            assert_eq!(r["deleted"], 2);
            let expected = if at_end { visible[at - 1] } else { visible[at + 2] };
            assert_eq!(s.selection, Selection::single(expected), "sort {params}, end {at_end}");
            assert!(deleted.iter().all(|id| s.catalog.photo(*id).is_none()));
            assert_eq!(s.undo.len(), undo_len + 1);
            let removed = s.catalog.to_snapshot();
            s.execute("edit.undo", &json!({})).unwrap();
            assert_eq!(s.catalog.to_snapshot(), snapshot);
            s.execute("edit.redo", &json!({})).unwrap();
            assert_eq!(s.catalog.to_snapshot(), removed);
        }
    }
    let mut s = demo();
    s.execute("library.selectAll", &json!({})).unwrap();
    s.execute("photo.deletePermanently", &json!({})).unwrap();
    assert!(s.visible().is_empty());
    assert_eq!(s.selection, Selection::default());
}

#[test]
fn permanently_deleting_explicit_targets_keeps_the_surviving_selection() {
    let mut s = demo();
    let visible = s.visible_cloned();
    s.execute("library.select", &json!({"ids": [visible[8], visible[9]], "active": visible[9]})).unwrap();
    let before = s.selection.clone();
    s.execute("photo.deletePermanently", &json!({"ids": [visible[3]]})).unwrap();
    assert_eq!(s.selection, before, "deleting an unselected photo doesn't change selection");
    s.execute("photo.deletePermanently", &json!({"ids": [visible[9]]})).unwrap();
    assert_eq!(s.selection, Selection::single(visible[8]), "partial deletion retains a selected survivor");
    let before = s.selection.clone();
    let snapshot = s.catalog.to_snapshot();
    assert!(s.execute("photo.deletePermanently", &json!({"ids": [999_999]})).is_err());
    assert_eq!(s.selection, before, "a refused deletion doesn't change selection");
    assert_eq!(s.catalog.to_snapshot(), snapshot);
}

/// `lensBlur.brushStroke` adds a stroke to the Focus or the Blur brush (clamped, undoable); hostile
/// input is an error; `lensBlur.brushReset` clears one brush or both.
#[test]
fn lens_blur_brush_strokes_and_reset() {
    let mut s = demo();
    let id = s.active().unwrap();
    s.execute(
        "lensBlur.brushStroke",
        &json!({"mode": "focus", "points": [[0.2, 0.3], [0.25, 0.3]], "size": 9.0, "amount": 40, "feather": f64::NAN, "autoMask": true}),
    )
    .unwrap();
    s.execute("lensBlur.brushStroke", &json!({"mode": "blur", "points": [[0.7, 0.6]]})).unwrap();
    let d = s.develop_of(id).unwrap();
    let (f, b) = (&d.lens_blur.focus_strokes, &d.lens_blur.blur_strokes);
    assert_eq!((f.len(), b.len()), (1, 1));
    assert_eq!(f[0].points.len(), 2);
    assert!(f[0].size == 0.5 && f[0].density == 40.0 && f[0].feather == lightcraft_develop::BrushStroke::default().feather && f[0].auto_mask);
    for bad in [
        json!({"mode": "sideways", "points": [[0.5, 0.5]]}),
        json!({"mode": "focus", "points": []}),
        json!({"mode": "focus"}),
        json!({"mode": "blur", "points": [[0.5, 0.5]], "pressure": [0.5, 0.5]}),
    ] {
        assert!(s.execute("lensBlur.brushStroke", &bad).is_err(), "{bad}");
    }
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.develop_of(id).unwrap().lens_blur.blur_strokes.is_empty(), "a stroke is one undo step");
    s.execute("lensBlur.brushStroke", &json!({"mode": "blur", "points": [[0.7, 0.6]]})).unwrap();
    s.execute("lensBlur.brushReset", &json!({"mode": "blur"})).unwrap();
    let d = s.develop_of(id).unwrap();
    assert!(d.lens_blur.blur_strokes.is_empty() && d.lens_blur.focus_strokes.len() == 1);
    assert!(s.execute("lensBlur.brushReset", &json!({"mode": "nope"})).is_err());
    s.execute("lensBlur.brushReset", &json!({})).unwrap();
    assert!(s.develop_of(id).unwrap().lens_blur.focus_strokes.is_empty());
}

/// `lensBlur.bokeh` sets every shape by its JSON name (one undo step each); an unknown or missing
/// name is an error and changes nothing.
#[test]
fn lens_blur_bokeh_sets_each_shape() {
    use lightcraft_develop::Bokeh;
    let mut s = demo();
    let id = s.active().unwrap();
    for (name, b) in
        [("bubble", Bokeh::Bubble), ("blades5", Bokeh::Blades5), ("ring", Bokeh::Ring), ("catEye", Bokeh::CatEye), ("circle", Bokeh::Circle)]
    {
        s.execute("lensBlur.bokeh", &json!({"bokeh": name})).unwrap();
        assert_eq!(s.develop_of(id).unwrap().lens_blur.bokeh, b, "{name}");
    }
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.develop_of(id).unwrap().lens_blur.bokeh, Bokeh::CatEye, "a shape is one undo step");
    for bad in [json!({"bokeh": "heart"}), json!({"bokeh": 3}), json!({})] {
        assert!(s.execute("lensBlur.bokeh", &bad).is_err(), "{bad}");
    }
    assert_eq!(s.develop_of(id).unwrap().lens_blur.bokeh, Bokeh::CatEye);
}

/// `lensBlur.findSubject` without the SAM 3 model (or in a build without AI masks) is an error that
/// leaves the photo as it was: no empty mask, the blur not switched on.
#[test]
fn find_subject_without_the_model_changes_nothing() {
    let mut s = demo();
    let id = s.active().unwrap();
    // (never the machine's own model: a folder that has none)
    s.segmenter.dir = Some(std::env::temp_dir().join(format!("lc-no-sam3-{}", std::process::id())));
    let before = s.develop_of(id).unwrap();
    let e = s.execute("lensBlur.findSubject", &json!({})).unwrap_err();
    assert!(e.to_string().contains("SAM 3") || e.to_string().contains("AI masks"), "{e}");
    let after = s.develop_of(id).unwrap();
    assert!(after.masks.is_empty() && !after.lens_blur.enabled);
    assert_eq!(*before, *after);
}

/// Deleting the mask that is the Lens Blur focus clears the focus, so a new mask that gets the same
/// id doesn't become the focus; undo brings both back.
#[test]
fn deleting_the_focus_mask_clears_the_lens_blur_focus() {
    let mut s = demo();
    let id = s.active().unwrap();
    let radial = json!({"kind": "radial", "center": [0.5, 0.5], "rx": 0.2, "ry": 0.2});
    s.execute("mask.add", &radial).unwrap();
    let mid = s.develop_of(id).unwrap().masks[0].id;
    s.execute("develop.merge", &json!({"settings": {"lens_blur": {"enabled": true, "amount": 50, "focus_mask": mid}}})).unwrap();
    s.execute("mask.delete", &json!({"id": mid})).unwrap();
    assert_eq!(s.develop_of(id).unwrap().lens_blur.focus_mask, None);
    // a new mask takes the freed id, and stays an ordinary mask
    s.execute("mask.add", &radial).unwrap();
    let d = s.develop_of(id).unwrap();
    assert_eq!(d.masks[0].id, mid);
    assert_eq!(d.lens_blur.focus_mask, None);
    // undoing the add and the delete brings the focus back with its mask
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.develop_of(id).unwrap().lens_blur.focus_mask, Some(mid));
    // other mask edits keep it
    s.execute("mask.adjust", &json!({"values": {"exposure": 0.5}})).unwrap();
    assert_eq!(s.develop_of(id).unwrap().lens_blur.focus_mask, Some(mid));
}

/// `mask.brushStroke {connect: true}` (a ⇧-click) starts from the last point of the mask's last stroke: one straight
/// stroke when the brush is unchanged, pieces whose size, feather and flow step from the last stroke's to the new
/// values when it changed, and a plain dab when there is nothing to connect to.
#[test]
fn connected_brush_strokes_start_where_the_last_one_ended() {
    use lightcraft_develop::MaskShape;
    use lightcraft_geom::Point;
    let mut s = demo();
    let id = s.active().unwrap();
    let r = s.execute("mask.brushStroke", &json!({"points": [[0.2, 0.5]], "size": 0.02, "connect": true})).unwrap();
    assert_eq!(r["connected"], false, "nothing to connect to: a dab");
    let strokes = |s: &Session| {
        let d = s.develop_of(id).unwrap();
        let MaskShape::Brush { strokes } = &d.masks[0].components[0].shape else { panic!("brush") };
        strokes.clone()
    };
    assert_eq!(strokes(&s)[0].points.len(), 1);
    let r = s.execute("mask.brushStroke", &json!({"points": [[0.6, 0.5]], "size": 0.02, "connect": true})).unwrap();
    assert_eq!(r["connected"], true);
    let line = strokes(&s);
    assert_eq!(line.len(), 2);
    assert_eq!(line[1].points, vec![Point::new(0.2, 0.5), Point::new(0.6, 0.5)]);
    // a bigger, softer brush: the segment tapers from the last stroke's values to the new ones
    let r = s.execute("mask.brushStroke", &json!({"points": [[0.6, 0.9]], "size": 0.04, "feather": 80, "connect": true})).unwrap();
    assert_eq!(r["connected"], true);
    let all = strokes(&s);
    let taper = &all[2..];
    assert!(taper.len() > 4, "{} pieces", taper.len());
    assert_eq!(taper[0].points[0], Point::new(0.6, 0.5), "from the last stroke's end");
    assert_eq!(*taper.last().unwrap().points.last().unwrap(), Point::new(0.6, 0.9), "to the click");
    assert!(taper.windows(2).all(|w| w[1].size >= w[0].size && w[1].feather >= w[0].feather && w[0].points[1] == w[1].points[0]));
    assert!((taper.last().unwrap().size - 0.04).abs() < 1e-12 && (taper.last().unwrap().feather - 80.0).abs() < 1e-9);
    assert!(taper[0].size > 0.02 && taper[0].size < 0.04);
    // all of it is one undo step
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(strokes(&s).len(), 2);
}

/// A stroke sent again as it grows (its effect shows while painting) replaces itself; earlier strokes stay.
#[test]
fn a_stroke_sent_again_as_it_grows_replaces_itself() {
    let mut s = demo();
    s.execute("mask.add", &json!({"kind": "brush"})).unwrap();
    s.execute("mask.brushStroke", &json!({"points": [[0.1, 0.1]]})).unwrap();
    s.execute("mask.brushStroke", &json!({"points": [[0.2, 0.2], [0.3, 0.2]]})).unwrap();
    for n in [3, 4] {
        let pts: Vec<[f64; 2]> = (0..n).map(|i| [0.2 + 0.1 * i as f64, 0.2]).collect();
        s.execute("mask.brushStroke", &json!({"points": pts, "continue": true})).unwrap();
    }
    let dev = active_dev(&s);
    let Some(lightcraft_develop::MaskShape::Brush { strokes }) = dev.masks.first().and_then(|m| m.components.first()).map(|c| &c.shape) else {
        panic!("a brush mask")
    };
    assert_eq!(strokes.iter().map(|s| s.points.len()).collect::<Vec<_>>(), vec![1, 4], "the earlier stroke stays, the live one is replaced");
}

#[test]
fn a_mask_id_at_the_limit_does_not_overflow_the_next_masks() {
    let mut s = demo();
    s.execute("develop.merge", &json!({"settings": {"masks": [{"id": u32::MAX, "name": "Pasted"}]}})).unwrap();
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    s.execute("mask.duplicate", &json!({})).unwrap();
    let ids: Vec<u32> = active_dev(&s).masks.iter().map(|m| m.id).collect();
    assert_eq!(ids.len(), 3);
    assert!(ids.iter().enumerate().all(|(i, id)| !ids[..i].contains(id)), "distinct ids: {ids:?}");
}

#[test]
fn brush_strokes_keep_pen_pressure_and_refuse_bad_lists() {
    let mut s = demo();
    s.execute("mask.add", &json!({"kind": "brush"})).unwrap();
    s.execute("mask.brushStroke", &json!({"points": [[0.2, 0.2], [0.3, 0.3]], "pressure": [0.25, 7.0]})).unwrap();
    let lightcraft_develop::MaskShape::Brush { strokes } = &active_dev(&s).masks[0].components[0].shape else { panic!("a brush") };
    assert_eq!(strokes[0].pressure, vec![0.25, 1.0], "kept, clamped to 0..1");
    for bad in [json!([0.5, 0.5, 0.5]), json!("hard"), json!([0.5, "x"])] {
        assert!(s.execute("mask.brushStroke", &json!({"points": [[0.2, 0.2], [0.3, 0.3]], "pressure": bad})).is_err(), "{bad}");
    }
    s.execute("mask.brushStroke", &json!({"points": [[0.4, 0.4]]})).unwrap();
    let lightcraft_develop::MaskShape::Brush { strokes } = &active_dev(&s).masks[0].components[0].shape else { panic!("a brush") };
    assert!(strokes[1].pressure.is_empty(), "a mouse stroke has no pressure data");
    let json = serde_json::to_string(&strokes[1]).unwrap();
    assert!(!json.contains("pressure"), "and stores none: {json}");
}

/// A ⇧-click line carries pen pressure: the last dab's at its start and the click's at its end, stepping along a
/// tapered line; with no pressure on either side there is none.
#[test]
fn connected_brush_strokes_carry_pen_pressure() {
    use lightcraft_develop::MaskShape;
    let mut s = demo();
    let id = s.active().unwrap();
    let strokes = |s: &Session| {
        let d = s.develop_of(id).unwrap();
        let MaskShape::Brush { strokes } = &d.masks[0].components[0].shape else { panic!("brush") };
        strokes.clone()
    };
    s.execute("mask.brushStroke", &json!({"points": [[0.2, 0.5]], "size": 0.02, "pressure": [0.4]})).unwrap();
    s.execute("mask.brushStroke", &json!({"points": [[0.6, 0.5]], "size": 0.02, "pressure": [1.0], "connect": true})).unwrap();
    assert_eq!(strokes(&s)[1].pressure, vec![0.4, 1.0]);
    s.execute("mask.brushStroke", &json!({"points": [[0.6, 0.9]], "size": 0.04, "pressure": [0.2], "connect": true})).unwrap();
    let taper = &strokes(&s)[2..];
    assert!(taper.iter().all(|t| t.pressure.len() == 2));
    assert!((taper[0].pressure[0] - 1.0).abs() < 1e-6 && (taper.last().unwrap().pressure[1] - 0.2).abs() < 1e-6);
    assert!(taper.windows(2).all(|w| w[1].pressure[0] <= w[0].pressure[0]));
    // a mouse: no pressure anywhere
    let mut m = demo();
    m.execute("mask.brushStroke", &json!({"points": [[0.2, 0.5]], "size": 0.02})).unwrap();
    m.execute("mask.brushStroke", &json!({"points": [[0.6, 0.5]], "size": 0.02, "connect": true})).unwrap();
    let d = m.develop_of(m.active().unwrap()).unwrap();
    let MaskShape::Brush { strokes } = &d.masks[0].components[0].shape else { panic!("brush") };
    assert!(strokes[1].pressure.is_empty());
}

#[test]
fn masks_crop_and_render() {
    let mut s = demo();
    s.execute("mask.add", &json!({"kind": "radial", "center": [0.5, 0.5]})).unwrap();
    s.execute("mask.adjust", &json!({"values": {"exposure": 1.0}})).unwrap();
    s.execute("mask.brushStroke", &json!({"points": [[0.2, 0.2], [0.3, 0.3]], "size": 0.05})).unwrap();
    let d = active_dev(&s);
    assert_eq!(d.masks.len(), 1);
    assert_eq!(d.masks[0].components.len(), 2);
    s.execute("crop.aspect", &json!({"aspect": "1x1"})).unwrap();
    s.execute("crop.straighten", &json!({"angle": 5.0})).unwrap();
    let id = s.active().unwrap();
    let r = s.render_now(id, 200, 200).unwrap();
    assert_eq!((r.image.width, r.image.height), (200, 200));
    s.execute("develop.auto", &json!({})).unwrap();
    s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
    s.execute("develop.wbPick", &json!({"x": 0.5, "y": 0.5})).unwrap();
}

/// The 5×5 mean at normalized `(x, y)` of the oriented source, as `develop.wbPick` and
/// `develop.mixerNeutralPick` sample a point (the command's own helper, mirrored here).
fn picked_sample(o: &lightcraft_raster::Rgb32f, x: f64, y: f64) -> [f32; 3] {
    let (cx, cy) = ((x.clamp(0.0, 1.0) * o.width as f64) as isize, (y.clamp(0.0, 1.0) * o.height as f64) as isize);
    let mut acc = [0.0f32; 3];
    for dy in -2..=2 {
        for dx in -2..=2 {
            let c = o.get_clamped(cx + dx, cy + dy);
            for i in 0..3 {
                acc[i] += c[i] / 25.0;
            }
        }
    }
    acc
}

/// The render's colour over the same 5×5 window [`picked_sample`] reads, averaged in linear light and
/// encoded back to 8-bit sRGB: what the pick promises is that this patch renders neutral, so a check on
/// one pixel of it could pass or fail on the photo's texture rather than on the pick.
fn rendered_spot(img: &lightcraft_raster::Rgba8, x: f64, y: f64) -> [u8; 3] {
    use lightcraft_color::transfer::{decode_srgb8, encode_srgb8};
    let (cx, cy) = ((x.clamp(0.0, 1.0) * img.width as f64) as isize, (y.clamp(0.0, 1.0) * img.height as f64) as isize);
    let mut acc = [0.0f32; 3];
    for dy in -2..=2 {
        for dx in -2..=2 {
            let c = img.get_clamped(cx + dx, cy + dy);
            for i in 0..3 {
                acc[i] += decode_srgb8(c[i]) / 25.0;
            }
        }
    }
    acc.map(encode_srgb8)
}

/// Issue #2158: `develop.mixerNeutralPick` makes the picked spot render neutral (white balance at
/// the mixer's input), composes over a mix already set, and each pick is one undo step.
#[test]
fn mixer_neutral_pick_neutralizes_and_composes_as_one_undo_step() {
    use crate::media::SourceLevel;
    use lightcraft_develop::ChannelMixer;

    let mut s = demo();
    let id = s.active().unwrap();
    let d = s.develop_of(id).unwrap_or_default();
    let src = s.source_now(id, SourceLevel::Thumb).unwrap();
    let o = src.oriented(d.orientation);
    // spots to pick on the demo photo: a mildly coloured one (within the ±200 % sliders) and the
    // most saturated bright one (another colour, so the second pick composes over the first)
    let (mut mild, mut strong) = (None, None);
    let mut best_chroma = 0.0f32;
    for yi in 2..14 {
        for xi in 2..22 {
            let (x, y) = (xi as f64 / 24.0, yi as f64 / 16.0);
            let c = picked_sample(&o, x, y);
            let lum = 0.2627 * c[0] + 0.678 * c[1] + 0.0593 * c[2];
            let chroma = (c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])) / (c[0].max(c[1]).max(c[2]) + 1e-6);
            if lum > 0.05 && (0.1..0.3).contains(&chroma) && mild.is_none() {
                mild = Some((x, y, chroma));
            }
            if lum > 0.05 && chroma > best_chroma {
                best_chroma = chroma;
                strong = Some((x, y, chroma));
            }
        }
    }
    let (Some((mx, my, mc)), Some((sx, sy, sc))) = (mild, strong) else { panic!("the demo photo has no mild and saturated bright spots") };
    assert!(sc > mc + 0.1, "the second spot is more saturated: {mc} vs {sc}");
    // the render at the thumb's own size, read over the window the pick sampled
    let render_at = |s: &mut Session, x: f64, y: f64| {
        let r = s.render_now(id, o.width, o.height).unwrap();
        rendered_spot(&r.image, x, y)
    };
    let before = render_at(&mut s, mx, my);
    assert!(
        before[0].abs_diff(before[1]).max(before[1].abs_diff(before[2])) > 4,
        "the mild spot starts coloured, or the test says nothing: {before:?}"
    );

    // the mild pick: nothing has to scale, nothing comes out darker, and the spot renders neutral
    let r = s.execute("develop.mixerNeutralPick", &json!({"x": mx, "y": my})).unwrap();
    assert_eq!(r["scaled"], json!(1.0), "{r}");
    assert_eq!(r["darker"], json!(0.0), "{r}");
    let first = active_dev(&s).channel_mixer;
    assert!(!first.is_identity(), "the pick set the mixer: {first:?}");
    assert_eq!(active_dev(&s).light.exposure, 0.0);
    let after = render_at(&mut s, mx, my);
    assert!(after[0].abs_diff(after[1]).max(after[1].abs_diff(after[2])) <= 3, "the picked spot renders neutral: {after:?}");

    // the saturated spot on top of that: still neutral, the entries stay in the sliders' range
    let r = s.execute("develop.mixerNeutralPick", &json!({"x": sx, "y": sy})).unwrap();
    assert!(r["scaled"].as_f64().is_some_and(|f| f <= 1.0), "{r}");
    let second = active_dev(&s).channel_mixer;
    assert!(second.rows().iter().flatten().all(|v| (-200.0..=200.0).contains(v)), "{second:?}");
    let after = render_at(&mut s, sx, sy);
    assert!(
        after[0].abs_diff(after[1]).max(after[1].abs_diff(after[2])) <= 3,
        "the second spot renders neutral through the composed mixer: {after:?}"
    );

    // each pick is one undo step (the mixer and any Exposure it added)
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(active_dev(&s).channel_mixer, first);
    assert_eq!(active_dev(&s).light.exposure, 0.0, "undo restores Exposure with the mixer");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(active_dev(&s).channel_mixer, ChannelMixer::default());
    assert_eq!(active_dev(&s).light.exposure, 0.0);
}

/// The setup of the scaled-down pick: the demo photo under `process`, its spot, and how that spot's render reads.
struct ScaledPick {
    s: Session,
    id: lightcraft_catalog::PhotoId,
    size: (usize, usize),
    spot: (f64, f64),
    /// The spot's rendered luminance on the 0..255 scale.
    luma: Box<dyn Fn(&mut Session) -> f32>,
}

fn scaled_pick(process: lightcraft_develop::Process) -> ScaledPick {
    use crate::media::SourceLevel;

    let mut s = demo();
    let id = s.active().unwrap();
    let d = lightcraft_develop::DevelopSettings { process: process.version(), ..active_dev(&s) };
    s.set_develop(id, d, "Process").unwrap();
    // a warm white balance on the raw demo photo pushes its bright spots far enough apart in the
    // channels that a pick cannot stay inside ±200 % — the infrared situation
    s.execute("develop.wb", &json!({"mode": "custom", "temp": 2000.0, "tint": 0.0})).unwrap();
    let d = s.develop_of(id).unwrap_or_default();
    let src = s.source_now(id, SourceLevel::Thumb).unwrap();
    let o = src.oriented(d.orientation);
    let wb = lightcraft_pipeline::local::wb_matrix_for(&s.source_info(id), &d);
    let spot = |x: f64, y: f64, wb: Option<[[f32; 3]; 3]>| {
        let mut c = picked_sample(&o, x, y);
        if let Some(m) = wb {
            c = [
                m[0][0] * c[0] + m[0][1] * c[1] + m[0][2] * c[2],
                m[1][0] * c[0] + m[1][1] * c[1] + m[1][2] * c[2],
                m[2][0] * c[0] + m[2][1] * c[1] + m[2][2] * c[2],
            ];
        }
        c
    };
    // the bright spot whose channels lie farthest apart after the white balance
    let mut pick = None;
    let mut best_ratio = 0.0f32;
    for yi in 2..14 {
        for xi in 2..22 {
            let (x, y) = (xi as f64 / 24.0, yi as f64 / 16.0);
            let c = spot(x, y, wb);
            let lum = 0.2627 * c[0] + 0.678 * c[1] + 0.0593 * c[2];
            let ratio = c[0].max(c[1]).max(c[2]) / c[0].min(c[1]).min(c[2]).max(1e-6);
            if lum > 0.05 && ratio > best_ratio {
                best_ratio = ratio;
                pick = Some((x, y));
            }
        }
    }
    let Some((x, y)) = pick else { panic!("no bright spot to pick") };

    // the render's 8-bit pixel, decoded back to linear and read as Rec.709 luminance on the 0..255
    // scale: the scale that "brightness kept" is true in (an sRGB-encoded colour of the same linear
    // luminance as a grey encodes to a lower encoded luma, so the encoded luma would misreport)
    let luma = Box::new(move |s: &mut Session| {
        let r = s.render_now(id, o.width, o.height).unwrap();
        let c = rendered_spot(&r.image, x, y);
        let lin = |v: u8| {
            let v = v as f32 / 255.0;
            (if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }) * 255.0
        };
        0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2])
    });
    ScaledPick { s, id, size: (o.width, o.height), spot: (x, y), luma }
}

/// Issue #2158: when the pick's mixer has to scale down to fit the ±200 % sliders, the photo comes
/// out darker by the stops the result reports (`darker`), Exposure is left alone (testers of the PR:
/// a raise piled up with every pick), and raising Exposure by exactly that much, as the picker's
/// message suggests, gives the spot its brightness back as a neutral grey.
#[test]
fn mixer_neutral_pick_says_how_much_darker_when_it_scales_down() {
    // (V48 shows this spot at its luminance; from V52 it is past the display peak and shown darker, see below)
    let ScaledPick { mut s, id, size, spot: (x, y), luma: render_luma } = scaled_pick(lightcraft_develop::Process::V48);
    let before = render_luma(&mut s);

    let r = s.execute("develop.mixerNeutralPick", &json!({"x": x, "y": y})).unwrap();
    let scaled = r["scaled"].as_f64().unwrap_or(1.0);
    assert!(scaled < 1.0, "this pick has to scale down: {r}");
    let darker = r["darker"].as_f64().unwrap_or(0.0);
    assert!((darker - -scaled.log2()).abs() < 1e-9, "{darker} vs log2(1/{scaled})");
    assert_eq!(active_dev(&s).light.exposure, 0.0, "Exposure is the photographer's: untouched");

    // darker, and neutral
    let after = render_luma(&mut s);
    assert!(after < before - 2.0, "the scale-down shows: {before} -> {after}");
    let r2 = s.render_now(id, size.0, size.1).unwrap();
    let c = rendered_spot(&r2.image, x, y);
    assert!(c[0].abs_diff(c[1]).max(c[1].abs_diff(c[2])) <= 3, "and it is neutral: {c:?}");

    // the message's advice: raising Exposure by `darker` brings the spot's brightness back
    s.execute("develop.set", &json!({"control": "light.exposure", "value": darker})).unwrap();
    let raised = render_luma(&mut s);
    assert!((raised - before).abs() <= 2.0, "Exposure +{darker:.2} gives the brightness back: {before} -> {raised}");

    // undo (the Exposure, then the pick) gives the mixer back
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    let d = active_dev(&s);
    assert_eq!(d.channel_mixer, lightcraft_develop::ChannelMixer::default());
    assert_eq!(d.light.exposure, 0.0);
    let undone = render_luma(&mut s);
    assert!((undone - before).abs() <= 1.0, "the render is back to where it was: {before} -> {undone}");
}

/// #5368: on V52 the same saturated spot starts out darker than its luminance, so the pick's lost gain shows less, or
/// not at all: `darker` is the mixer's gain reduction, not a promise about the look. The pick itself and where the spot
/// ends up are V48's.
#[test]
fn mixer_neutral_pick_on_a_saturated_spot_reports_the_gain_not_the_look() {
    let pick = |process| {
        let ScaledPick { mut s, id, size, spot: (x, y), luma } = scaled_pick(process);
        let before = luma(&mut s);
        let r = s.execute("develop.mixerNeutralPick", &json!({"x": x, "y": y})).unwrap();
        let after = luma(&mut s);
        let c = rendered_spot(&s.render_now(id, size.0, size.1).unwrap().image, x, y);
        assert!(c[0].abs_diff(c[1]).max(c[1].abs_diff(c[2])) <= 3, "{process:?}: neutral: {c:?}");
        (before, after, r)
    };
    let (old_before, old_after, old) = pick(lightcraft_develop::Process::V48);
    let (before, after, new) = pick(lightcraft_develop::Process::V52);
    assert!(new["scaled"].as_f64().is_some_and(|f| f < 1.0), "{new}");
    assert_eq!((&new["scaled"], &new["darker"]), (&old["scaled"], &old["darker"]));
    assert!((after - old_after).abs() <= 2.0, "as bright as V48's: {old_after} vs {after}");
    assert!(before - after < old_before - old_after - 2.0, "the drop shows less: V48 {old_before} -> {old_after}, V52 {before} -> {after}");
}

/// Issue #2158: a pick with the Channel Mixer section's eye off switches the section on in the same
/// undo step and computes from the stored mixer (the one that will render once it is on), so the
/// picked spot really comes out neutral; one undo restores both the mixer and the section's off state.
#[test]
fn mixer_neutral_pick_with_the_section_off_switches_it_on() {
    use crate::media::SourceLevel;

    let mut s = demo();
    let id = s.active().unwrap();
    // a stored mix the render ignores while the eye is off — and that would keep the spot coloured
    // if the pick computed from the identity: its red output takes 20 % of green (M·[1,1,1] is not
    // neutral), so a neutral render proves the pick composed over the stored mixer
    s.execute("develop.set", &json!({"control": "channelMixer.red.green", "value": 20.0})).unwrap();
    let stored = active_dev(&s).channel_mixer;
    assert!(!stored.is_identity());
    s.execute("develop.sectionEnabled", &json!({"section": "channelMixer", "enabled": false})).unwrap();
    assert!(!active_dev(&s).section_enabled("channelMixer"));

    // a mildly coloured bright spot, as the composing test picks
    let d = s.develop_of(id).unwrap_or_default();
    let src = s.source_now(id, SourceLevel::Thumb).unwrap();
    let o = src.oriented(d.orientation);
    let mut pick = None;
    for yi in 2..14 {
        for xi in 2..22 {
            let (x, y) = (xi as f64 / 24.0, yi as f64 / 16.0);
            let c = picked_sample(&o, x, y);
            let lum = 0.2627 * c[0] + 0.678 * c[1] + 0.0593 * c[2];
            let chroma = (c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])) / (c[0].max(c[1]).max(c[2]) + 1e-6);
            if lum > 0.05 && (0.1..0.3).contains(&chroma) {
                pick = Some((x, y));
                break;
            }
        }
        if pick.is_some() {
            break;
        }
    }
    let Some((x, y)) = pick else { panic!("the demo photo has no mildly coloured bright spot") };

    let r = s.execute("develop.mixerNeutralPick", &json!({"x": x, "y": y})).unwrap();
    assert_eq!(r["scaled"], json!(1.0), "{r}");
    let d = active_dev(&s);
    assert!(d.section_enabled("channelMixer"), "the pick switched the section on");
    assert!(!d.channel_mixer.is_identity(), "the pick composed over the stored mixer: {:?}", d.channel_mixer);
    let render = s.render_now(id, o.width, o.height).unwrap();
    let c = rendered_spot(&render.image, x, y);
    assert!(c[0].abs_diff(c[1]).max(c[1].abs_diff(c[2])) <= 3, "the picked spot renders neutral: {c:?}");

    // one undo step gives the stored mixer and the eye's off state back
    s.execute("edit.undo", &json!({})).unwrap();
    let d = active_dev(&s);
    assert_eq!(d.channel_mixer, stored, "undo restores the mixer");
    assert!(!d.section_enabled("channelMixer"), "undo restores the section's off state");
}

/// Issue #2158, from testers of the PR: picking never piles anything up. Picking the same spot
/// again gives the same mixer, and picking it after another mix (a red/blue swap) gives that mix
/// made neutral at the same spot; Exposure is never touched, even when the mixer has to scale down
/// (when the picker raised Exposure for the scale-down, every repeat pick added the raise again).
#[test]
fn mixer_neutral_pick_again_changes_nothing() {
    let mut s = demo();
    let id = s.active().unwrap();
    // the infrared situation: a warm white balance pushes a bright spot past the ±200 % sliders
    s.execute("develop.wb", &json!({"mode": "custom", "temp": 2000.0, "tint": 0.0})).unwrap();
    let d = s.develop_of(id).unwrap_or_default();
    let src = s.source_now(id, crate::media::SourceLevel::Thumb).unwrap();
    let o = src.oriented(d.orientation);
    let wb = lightcraft_pipeline::local::wb_matrix_for(&s.source_info(id), &d);
    let mut pick = None;
    let mut best_ratio = 0.0f32;
    for yi in 2..14 {
        for xi in 2..22 {
            let (x, y) = (xi as f64 / 24.0, yi as f64 / 16.0);
            let mut c = picked_sample(&o, x, y);
            if let Some(m) = wb {
                c = [
                    m[0][0] * c[0] + m[0][1] * c[1] + m[0][2] * c[2],
                    m[1][0] * c[0] + m[1][1] * c[1] + m[1][2] * c[2],
                    m[2][0] * c[0] + m[2][1] * c[1] + m[2][2] * c[2],
                ];
            }
            let lum = 0.2627 * c[0] + 0.678 * c[1] + 0.0593 * c[2];
            let ratio = c[0].max(c[1]).max(c[2]) / c[0].min(c[1]).min(c[2]).max(1e-6);
            if lum > 0.05 && ratio > best_ratio {
                best_ratio = ratio;
                pick = Some((x, y));
            }
        }
    }
    let Some((x, y)) = pick else { panic!("no bright spot to pick") };

    let r = s.execute("develop.mixerNeutralPick", &json!({"x": x, "y": y})).unwrap();
    assert!(r["scaled"].as_f64().is_some_and(|f| f < 1.0), "this pick has to scale down: {r}");
    let first = active_dev(&s).channel_mixer;
    for _ in 0..2 {
        let again = s.execute("develop.mixerNeutralPick", &json!({"x": x, "y": y})).unwrap();
        let m = active_dev(&s).channel_mixer;
        let same = first.rows().iter().flatten().zip(m.rows().iter().flatten()).all(|(a, b)| (a - b).abs() < 1e-6);
        assert!(same, "the same spot again gives the same mixer: {first:?} vs {m:?}");
        let (d1, d2) = (r["darker"].as_f64().unwrap_or(f64::NAN), again["darker"].as_f64().unwrap_or(f64::NAN));
        assert!((d1 - d2).abs() < 1e-9, "and the same report: {r} vs {again}");
        assert_eq!(active_dev(&s).light.exposure, 0.0, "Exposure untouched");
    }
    // another mix, then the same spot: still nothing in Exposure
    s.execute("develop.mixerSwapRB", &json!({})).unwrap();
    s.execute("develop.mixerNeutralPick", &json!({"x": x, "y": y})).unwrap();
    assert_eq!(active_dev(&s).light.exposure, 0.0, "Exposure untouched after another mix too");
    s.execute("develop.mixerNeutralPick", &json!({"x": x, "y": y})).unwrap();
    assert_eq!(active_dev(&s).light.exposure, 0.0);
}

/// Issue #2158, from testers of the PR: the pick lands the spot at the brightness it has with no
/// mix, whatever mix it starts from. Aiming for what the mix made of the spot made the result depend
/// on that mix (on an infrared raw, a mix pouring red into green raised Exposure by up to 3.5 stops
/// and blew the photo out). Here, from a mix that drives red negative at a green spot (the render
/// clamps it to zero, so that spot renders darker than with no mix) and from one that doubles green
/// (brighter), the picked spot renders within 2/255 of its no-mix brightness — once Exposure takes
/// back what a scale-down cost (`darker`, which the picker reports and leaves to the photographer).
#[test]
fn mixer_neutral_pick_lands_the_spot_at_its_no_mix_brightness() {
    use crate::media::SourceLevel;

    let mut s = demo();
    let id = s.active().unwrap();
    let d = s.develop_of(id).unwrap_or_default();
    let src = s.source_now(id, SourceLevel::Thumb).unwrap();
    let o = src.oriented(d.orientation);
    let wb = lightcraft_pipeline::local::wb_matrix_for(&s.source_info(id), &d);
    let spot = |x: f64, y: f64| {
        let mut c = picked_sample(&o, x, y);
        if let Some(m) = wb {
            c = [
                m[0][0] * c[0] + m[0][1] * c[1] + m[0][2] * c[2],
                m[1][0] * c[0] + m[1][1] * c[1] + m[1][2] * c[2],
                m[2][0] * c[0] + m[2][1] * c[1] + m[2][2] * c[2],
            ];
        }
        c
    };
    // the green-dominant bright spot where red − 2·green is most negative
    let mut pick = None;
    let mut best = 0.0f32;
    for yi in 2..14 {
        for xi in 2..22 {
            let (x, y) = (xi as f64 / 24.0, yi as f64 / 16.0);
            let c = spot(x, y);
            let lum = 0.2627 * c[0] + 0.678 * c[1] + 0.0593 * c[2];
            let negative = 2.0 * c[1] - c[0];
            if lum > 0.05 && negative > best {
                best = negative;
                pick = Some((x, y));
            }
        }
    }
    let Some((x, y)) = pick else { panic!("no green-dominant bright spot") };
    let render_luma = |s: &mut Session| {
        let r = s.render_now(id, o.width, o.height).unwrap();
        let c = rendered_spot(&r.image, x, y);
        let lin = |v: u8| {
            let v = v as f32 / 255.0;
            (if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }) * 255.0
        };
        0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2])
    };
    let own = render_luma(&mut s);

    for (control, value, darker) in [("channelMixer.red.green", -200.0, true), ("channelMixer.green.green", 200.0, false)] {
        s.execute("develop.reset", &json!({})).unwrap();
        s.execute("develop.set", &json!({"control": control, "value": value})).unwrap();
        let mixed = render_luma(&mut s);
        assert!(
            if darker { mixed < own - 5.0 } else { mixed > own + 5.0 },
            "sanity: {control} {value} moves the spot's brightness, or the test says nothing: {own} -> {mixed}"
        );
        let r = s.execute("develop.mixerNeutralPick", &json!({"x": x, "y": y})).unwrap();
        assert!(r["scaled"].as_f64().is_some_and(|f| f <= 1.0), "{r}");
        assert_eq!(active_dev(&s).light.exposure, 0.0, "the picker leaves Exposure alone");
        let darker = r["darker"].as_f64().unwrap_or(0.0);
        if darker > 0.0 {
            s.execute("develop.set", &json!({"control": "light.exposure", "value": darker})).unwrap();
        }
        let after = render_luma(&mut s);
        assert!((after - own).abs() <= 2.0, "{control} {value}: the spot's no-mix brightness, not the mixed one: {own} (mixed {mixed}) -> {after}");
    }
}

/// Issue #2158: the swap with the Channel Mixer section's eye off switches the section on in the
/// same undo step — a swap the render ignores would look like a dead button — and one undo
/// restores both the rows and the off state.
#[test]
fn mixer_swap_rb_with_the_section_off_switches_it_on() {
    let mut s = demo();
    s.execute("develop.set", &json!({"control": "channelMixer.red.red", "value": 60.0})).unwrap();
    s.execute("develop.set", &json!({"control": "channelMixer.blue.blue", "value": 40.0})).unwrap();
    let stored = active_dev(&s).channel_mixer;
    assert!(!stored.is_identity());
    s.execute("develop.sectionEnabled", &json!({"section": "channelMixer", "enabled": false})).unwrap();
    assert!(!active_dev(&s).section_enabled("channelMixer"));

    s.execute("develop.mixerSwapRB", &json!({})).unwrap();
    let d = active_dev(&s);
    assert!(d.section_enabled("channelMixer"), "the swap switched the section on");
    assert_eq!((d.channel_mixer.red, d.channel_mixer.green, d.channel_mixer.blue), (stored.blue, stored.green, stored.red), "the output rows swap");

    // one undo step gives the stored rows and the eye's off state back
    s.execute("edit.undo", &json!({})).unwrap();
    let d = active_dev(&s);
    assert_eq!(d.channel_mixer, stored, "undo restores the rows");
    assert!(!d.section_enabled("channelMixer"), "undo restores the section's off state");
}

/// Issue #2158: `develop.mixerSwapRB` swaps the red and blue output rows in one undo step, twice is
/// the identity, and `develop.mixerNeutralPick` refuses a singular mixer without changing anything.
#[test]
fn mixer_swap_rb_and_the_singular_pick_error() {
    let mut s = demo();
    s.execute("develop.set", &json!({"control": "channelMixer.red.red", "value": 120.0})).unwrap();
    s.execute("develop.set", &json!({"control": "channelMixer.blue.green", "value": -40.0})).unwrap();
    let before = active_dev(&s).channel_mixer;
    assert!(!before.is_identity());
    s.execute("develop.mixerSwapRB", &json!({})).unwrap();
    let swapped = active_dev(&s).channel_mixer;
    assert_eq!((swapped.red, swapped.green, swapped.blue), (before.blue, before.green, before.red));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(active_dev(&s).channel_mixer, before, "the swap is one undo step");
    s.execute("develop.mixerSwapRB", &json!({})).unwrap();
    s.execute("develop.mixerSwapRB", &json!({})).unwrap();
    assert_eq!(active_dev(&s).channel_mixer, before, "swapping twice restores it");

    // three identical rows: the mixer is singular, and the pick says so instead of panicking
    for (control, value) in [
        ("channelMixer.red.red", 100.0),
        ("channelMixer.green.red", 100.0),
        ("channelMixer.green.green", 0.0),
        ("channelMixer.blue.red", 100.0),
        ("channelMixer.blue.green", 0.0),
        ("channelMixer.blue.blue", 0.0),
    ] {
        s.execute("develop.set", &json!({"control": control, "value": value})).unwrap();
    }
    let singular = active_dev(&s).channel_mixer;
    assert_eq!(singular.red, singular.green, "sanity: the rows really are identical");
    assert_eq!(singular.green, singular.blue);
    let err = s.execute("develop.mixerNeutralPick", &json!({"x": 0.5, "y": 0.5})).unwrap_err();
    assert!(err.to_string().contains("can't be made neutral at any spot"), "a mixer no spot can fix has its own message: {err}");
    assert_eq!(active_dev(&s).channel_mixer, singular, "the refused pick changes nothing");
}

/// Issue #2158 review: `preset.update` without `groups` keeps the preset's `channel_mixer` key even
/// when the active photo's mixer is the identity (`to_json` leaves it out, and the key — and with it
/// the preset's power to reset a mixed target — was dropped); applying the updated preset then
/// resets a mixed photo to the identity.
#[test]
fn preset_update_without_groups_keeps_a_stored_channel_mixer() {
    let mut s = demo();
    // a preset created from a mixed photo names the mixer in its keys
    s.execute("develop.set", &json!({"control": "channelMixer.red.red", "value": 0.0})).unwrap();
    s.execute("develop.set", &json!({"control": "channelMixer.red.blue", "value": 100.0})).unwrap();
    let r = s.execute("preset.create", &json!({"name": "swapped"})).unwrap();
    let pid = r["id"].as_str().unwrap().to_string();

    // back to the identity on the active photo, then update the preset without `groups`
    s.execute("develop.set", &json!({"control": "channelMixer.red.red", "value": 100.0})).unwrap();
    s.execute("develop.set", &json!({"control": "channelMixer.red.blue", "value": 0.0})).unwrap();
    assert!(active_dev(&s).channel_mixer.is_identity());
    s.execute("preset.update", &json!({"id": pid})).unwrap();

    // applying the preset to a mixed target resets its mixer to the identity
    let vis: Vec<_> = s.visible().to_vec();
    s.execute("library.select", &json!({"ids": [vis[1]], "active": vis[1]})).unwrap();
    s.execute("develop.set", &json!({"control": "channelMixer.green.green", "value": 40.0})).unwrap();
    assert!(!active_dev(&s).channel_mixer.is_identity());
    s.execute("preset.apply", &json!({"id": pid})).unwrap();
    assert!(active_dev(&s).channel_mixer.is_identity(), "the updated preset resets the mixer: {:?}", active_dev(&s).channel_mixer);
}

/// Auto applies to every selected photo, not only the highlighted one (#2184).
#[test]
fn auto_applies_to_every_selected_photo() {
    use lightcraft_catalog::PhotoId;
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().take(3).map(|p| p.id.0).collect();
    assert_eq!(ids.len(), 3, "the demo library has enough photos to select");
    s.execute("library.select", &json!({"ids": ids.clone(), "active": ids[1]})).unwrap();
    s.execute("develop.auto", &json!({})).unwrap();
    for id in ids {
        let d = (*s.develop_of(PhotoId(id)).unwrap()).clone();
        assert_eq!(d.light.contrast, 68.0, "photo {id} got Auto's contrast");
        assert_eq!(d.color.vibrance, 30.0, "photo {id} got Auto's vibrance");
    }
}

/// Auto Fix applies to the whole selection in one undo step, skips what it can't read and refuses
/// a wrong id (#4856).
#[test]
fn auto_fix_applies_to_the_selection_in_one_undo_step() {
    use lightcraft_catalog::{Op, Photo, PhotoId, Source};
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().take(2).map(|p| p.id.0).collect();
    let missing = s.catalog.alloc_photo_id();
    let photo = Photo::new(missing, Source::File { path: "/lightcraft-test/missing.jpg".into() }, "missing.jpg", "JPEG", 100, 100, "");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    let before: Vec<_> = ids.iter().map(|id| (*s.develop_of(PhotoId(*id)).unwrap()).clone()).collect();
    let mut selected = ids.clone();
    selected.push(missing.0);
    s.execute("library.select", &json!({"ids": selected, "active": ids[0]})).unwrap();
    let reply = s.execute("develop.autoFix", &json!({})).unwrap();
    assert_eq!((reply["fixed"].as_u64(), reply["skipped"].as_u64()), (Some(2), Some(1)), "{reply}");
    for (id, b) in ids.iter().zip(&before) {
        assert_ne!(*s.develop_of(PhotoId(*id)).unwrap(), *b, "photo {id} was fixed");
    }
    s.execute("edit.undo", &json!({})).unwrap();
    for (id, b) in ids.iter().zip(&before) {
        assert_eq!(*s.develop_of(PhotoId(*id)).unwrap(), *b, "one undo restores photo {id}");
    }
    assert!(s.execute("develop.autoFix", &json!({"ids": [ids[0], 999_999]})).is_err(), "a wrong id is refused, not skipped");
    // a call that names its photo needs no selection (CLI, MCP)
    s.execute("library.select", &json!({"ids": []})).unwrap();
    let named = s.execute("develop.autoFix", &json!({"ids": [ids[1]]})).unwrap();
    assert_eq!(named["fixed"].as_u64(), Some(1), "{named}");
    for junk in [json!({"ids": "junk"}), json!({"ids": [-1, 1.5, null]}), json!({"ids": [u64::MAX]}), json!([1, 2])] {
        let _ = s.execute("develop.autoFix", &junk); // an error or nothing, never a panic
    }
}

/// A photo that can't be read is left out: the rest of the selection still gets Auto.
#[test]
fn auto_skips_a_selected_photo_it_cannot_read() {
    use lightcraft_catalog::{Op, Photo, PhotoId, Source};
    let mut s = demo();
    let good = s.catalog.photos().next().unwrap().id;
    let missing = s.catalog.alloc_photo_id();
    let photo = Photo::new(missing, Source::File { path: "/lightcraft-test/missing.jpg".into() }, "missing.jpg", "JPEG", 100, 100, "");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    s.execute("library.select", &json!({"ids": [missing.0, good.0], "active": good.0})).unwrap();
    s.execute("develop.auto", &json!({})).unwrap();
    assert_eq!(s.develop_of(PhotoId(good.0)).unwrap().color.vibrance, 30.0, "the readable photo got Auto");
    s.execute("library.select", &json!({"ids": [missing.0], "active": missing.0})).unwrap();
    assert!(s.execute("develop.auto", &json!({})).is_err(), "with nothing readable the error is reported");
    assert!(s.execute("develop.auto", &json!({"ids": [good.0, 999_999]})).is_err(), "a wrong id is refused, not skipped");
}

/// A call that names its photos (`ids`, or `id`) is not held back by the selection, as `develop.updateProcess`'s is
/// not: an agent's `develop.auto {ids}` works with nothing selected (#1752). A list that names none is refused, as
/// `develop.updateProcess` refuses it, not a success that set nothing.
#[test]
fn auto_on_named_photos_needs_no_selection() {
    use lightcraft_catalog::PhotoId;
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().take(4).map(|p| p.id.0).collect();
    let (ids, single, bystander) = (ids[..2].to_vec(), ids[2], ids[3]);
    let dev = |s: &Session, id: u64| s.develop_of(PhotoId(id)).map(|d| (*d).clone()).unwrap_or_default();
    s.selection = Default::default();
    // Shift+A from the UI sends no `ids`: with nothing selected it still gets the selection gate's message
    let e = s.execute("develop.auto", &json!({})).unwrap_err().to_string();
    assert!(e.contains("no photos selected"), "nothing named and nothing selected: {e}");
    assert!(s.execute("develop.auto", &json!({"ids": [999_999]})).is_err(), "a wrong id is still refused");
    assert!(s.execute("develop.auto", &json!({"ids": [ids[0], 999_999]})).is_err(), "a wrong id refuses the whole call");
    assert!(s.execute("develop.auto", &json!({"ids": []})).is_err(), "an empty list names no photos");
    for id in &ids {
        assert!(dev(&s, *id).is_unedited(), "photo {id} is untouched by the refused calls");
    }
    // named photos need no selection
    s.execute("develop.auto", &json!({"ids": ids.clone()})).unwrap();
    for id in &ids {
        assert_eq!(dev(&s, *id).color.vibrance, 30.0, "photo {id} got Auto with nothing selected");
    }
    // and a selected photo is not a target when the call names its photos
    s.selection.active = Some(PhotoId(bystander));
    let untouched = dev(&s, bystander);
    s.execute("develop.auto", &json!({"ids": ids.clone()})).unwrap();
    assert_eq!(dev(&s, bystander), untouched, "the selected photo is not a target of a call that names its photos");
    s.execute("develop.auto", &json!({"id": single})).unwrap();
    assert_eq!(dev(&s, single).color.vibrance, 30.0, "the photo named by `id` got Auto");
    assert_eq!(dev(&s, bystander), untouched, "nor of a call that names one photo by `id`");
}

#[test]
fn versions_history_and_reset() {
    let mut s = demo();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    s.execute("version.create", &json!({"name": "bright"})).unwrap();
    s.execute("develop.reset", &json!({})).unwrap();
    assert!(active_dev(&s).is_unedited());
    s.execute("version.restore", &json!({"index": 0})).unwrap();
    assert_eq!(active_dev(&s).light.exposure, 1.0);
    let h = s.execute("history.list", &json!({})).unwrap();
    assert!(h["history"].as_array().unwrap().len() >= 3);
}

#[test]
fn op_log_replay_reproduces_catalog() {
    let mut s = demo();
    let snap = s.catalog.to_snapshot();
    let _ = s.drain_log();
    s.execute("photo.rate", &json!({"rating": 2})).unwrap();
    s.execute("develop.set", &json!({"control": "effects.dehaze", "value": 40})).unwrap();
    s.execute("album.create", &json!({"name": "X"})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    let log: String = s.drain_log().iter().map(lightcraft_catalog::Catalog::op_to_log_line).collect();
    let (c, _) = lightcraft_catalog::Catalog::from_snapshot_and_log(&snap, &log).unwrap();
    assert_eq!(c.to_snapshot(), s.catalog.to_snapshot());
}

/// Every command runs (or fails cleanly with an error) with empty params and has metadata.
#[test]
fn command_sweep() {
    let mut s = demo();
    // `aiDefringe.models.remove` would delete the model installed in the real defringe models folder
    let models = std::env::temp_dir().join(format!("lc-sweep-defringe-models-{}", std::process::id()));
    s.set_aidefringe_models_dir(Some(models.clone()));
    let mut ids = std::collections::HashSet::new();
    for c in command_specs() {
        assert!(ids.insert(c.id), "duplicate {}", c.id);
        assert!(!c.label.is_empty() && !c.params.is_empty(), "{}", c.id);
        // empty params make this one download from download.geonames.org into the real settings folder; its own tests run it against a loopback server
        if c.id == "metadata.downloadPlaceNames" {
            continue;
        }
        let _ = s.execute(c.id, &Value::Null);
    }
    // empty params must never start a download from the internet
    assert!(!s.place_names.download_started(), "the sweep started a place names download");
    assert!(s.commands().len() >= 70, "{}", s.commands().len());
    let _ = std::fs::remove_dir_all(&models);
}

#[test]
fn upright_and_guides_commands() {
    let mut s = demo();
    let r = s.execute("geometry.upright", &json!({"mode": "level"})).unwrap();
    assert_eq!(r["mode"], "level");
    let d = active_dev(&s);
    assert_eq!(d.geometry.upright, lightcraft_develop::Upright::Level);
    assert!(d.geometry.upright_transform.is_some(), "analysis result is stored");
    s.execute("geometry.upright", &json!({"mode": "off"})).unwrap();
    assert!(active_dev(&s).geometry.upright_transform.is_none());
    for i in 0..5 {
        let x = 0.1 + 0.15 * i as f64;
        s.execute("geometry.guides", &json!({"guides": [[x, 0.2, x + 0.02, 0.8]], "add": true})).unwrap();
    }
    let d = active_dev(&s);
    assert_eq!(d.geometry.upright, lightcraft_develop::Upright::Guided);
    assert_eq!(d.geometry.guides.len(), 4, "at most four guides");
    assert!((d.geometry.guides[0].0.x - 0.25).abs() < 1e-9, "oldest dropped");
    let id = s.active().unwrap();
    assert!(s.render_now(id, 160, 160).is_ok());
    assert!(s.execute("geometry.upright", &json!({"mode": "sideways"})).is_err());
}

#[test]
fn memory_report_counts_decoded_sources_and_renders() {
    let mut s = demo();
    let r = s.execute("library.memory", &json!({})).unwrap();
    assert_eq!(r["previewSources"]["count"], 0);
    assert!(r["gpu"]["allocated"].is_u64() && r.get("engineBytes").is_some());
    let id = s.active().unwrap();
    s.render_now(id, 800, 600).unwrap();
    let m = s.memory_report();
    assert_eq!(m.preview_sources.count, 1);
    // a 2560 px linear float source: 12 bytes per pixel
    assert!(m.preview_sources.bytes >= 12 * 2560 * 1000, "{:?}", m.preview_sources);
    assert_eq!(m.engine_bytes, m.thumb_sources.bytes + m.preview_sources.bytes + m.full_source.bytes + m.rendered.bytes);
    let r = s.thumb_job(id, 200).unwrap().run();
    s.accept(&r);
    let m = s.memory_report();
    assert_eq!(m.thumb_sources.count, 1);
    assert!(m.rendered.count >= 1, "the thumbnail render is cached");
}

/// The catalog is the library itself, not a cache: the memory budget doesn't hold it, however big
/// the library, so the report says what the records take beside the caches, not in their sum.
#[test]
fn memory_report_counts_the_catalog_beside_the_caches() {
    let mut s = demo();
    let photos = s.catalog.len();
    assert!(photos > 0);
    let m = s.memory_report();
    assert_eq!(m.catalog.count, photos);
    // at least each record's fixed part (the strings and lists a photo owns come on top)
    assert!(m.catalog.bytes >= photos * std::mem::size_of::<lightcraft_catalog::Photo>(), "{:?}", m.catalog);
    // outside the caches' sum
    assert_eq!(m.engine_bytes, m.thumb_sources.bytes + m.preview_sources.bytes + m.full_source.bytes + m.rendered.bytes);
    let r = s.execute("library.memory", &json!({})).unwrap();
    assert_eq!(r["catalog"]["count"], photos);
    assert_eq!(r["catalog"]["bytes"], m.catalog.bytes);
}

#[test]
fn paste_selected_settings_pastes_any_chosen_group_of_the_copied_photo() {
    let mut s = demo();
    let ids: Vec<_> = s.visible().iter().copied().take(2).collect();
    s.execute("library.select", &json!({"ids": [ids[0].0]})).unwrap();
    s.execute("develop.set", &json!({"values": {"light.exposure": 1.0, "color.vibrance": 30, "detail.sharpenAmount": 90}})).unwrap();
    s.execute("develop.copy", &json!({"groups": ["light", "color"]})).unwrap();
    // `detail` was left out of the copy: Paste Selected still pastes it, and only what was chosen
    s.execute("develop.paste", &json!({"ids": [ids[1].0], "groups": ["light", "detail"]})).unwrap();
    let d = s.develop_of(ids[1]).unwrap();
    let base = lightcraft_develop::DevelopSettings::default();
    assert_eq!(d.light.exposure, 1.0);
    assert_eq!(d.detail.sharpen_amount, 90.0);
    assert_eq!(d.color.vibrance, base.color.vibrance);
    // without groups: the copied groups
    s.execute("develop.reset", &json!({"ids": [ids[1].0]})).unwrap();
    s.execute("develop.paste", &json!({"ids": [ids[1].0]})).unwrap();
    let d = s.develop_of(ids[1]).unwrap();
    assert_eq!((d.light.exposure, d.color.vibrance), (1.0, 30.0));
    assert_eq!(d.detail.sharpen_amount, base.detail.sharpen_amount, "a plain paste leaves out what the copy left out");
}

/// The bottom bar keys a held Copy / Paste press by the clipboard's hash, made once at Copy: the
/// same contents hash alike wherever they were copied, and a change to the settings or the size
/// is a different clipboard.
#[test]
fn settings_clipboards_hash_by_their_contents() {
    use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
    use std::sync::Arc;
    let hash = |c: &crate::SettingsClipboard| BuildHasherDefault::<DefaultHasher>::default().hash_one(c);
    let mut settings = lightcraft_develop::DevelopSettings::default();
    settings.light.exposure = 1.0;
    let clip = |d: &lightcraft_develop::DevelopSettings, dims| crate::SettingsClipboard::new(Arc::new(d.clone()), dims);
    let a = clip(&settings, Some((6000.0, 4000.0)));
    let b = clip(&settings, Some((6000.0, 4000.0)));
    assert_eq!((&a, hash(&a)), (&b, hash(&b)), "copied twice, the same clipboard");
    let mut brighter = settings.clone();
    brighter.light.exposure = 1.5;
    for other in [clip(&brighter, Some((6000.0, 4000.0))), clip(&settings, Some((4000.0, 6000.0))), clip(&settings, None)] {
        assert_ne!(a, other);
        assert_ne!(hash(&a), hash(&other), "{other:?}");
    }
}

/// Two demo photos of the same shape and one of the other (landscape / portrait).
fn photos_by_shape(s: &mut Session) -> (lightcraft_catalog::PhotoId, lightcraft_catalog::PhotoId, lightcraft_catalog::PhotoId) {
    let vis = s.visible_cloned();
    let portrait = |id: &lightcraft_catalog::PhotoId| s.catalog.photo(*id).is_some_and(|p| p.height > p.width);
    let land: Vec<_> = vis.iter().copied().filter(|id| !portrait(id)).take(2).collect();
    let tall = vis.iter().copied().find(portrait).expect("the demo library has a portrait photo");
    (land[0], land[1], tall)
}

/// The crop of `id` in pixels of its oriented frame.
fn crop_px(s: &Session, id: lightcraft_catalog::PhotoId) -> lightcraft_geom::Rect {
    let p = s.catalog.photo(id).unwrap();
    let (w, h) = if p.develop.orientation.swaps_axes() { (p.height, p.width) } else { (p.width, p.height) };
    p.develop.crop.geometry.rect_px(w as f64, h as f64)
}

/// Issue #3056: Copy leaves crop and Remove out by default, as Lightroom does, so a plain paste
/// doesn't carry them; ticking them in Paste Selected Settings pastes them (they used to be dropped
/// because the clipboard held only the copied groups) onto every target, in one undo step.
#[test]
fn paste_selected_settings_pastes_crop_and_remove_left_out_of_the_copy() {
    let mut s = demo();
    let (a, b, c) = photos_by_shape(&mut s);
    let c2 = s.visible_cloned().into_iter().find(|id| ![a, b, c].contains(id) && s.catalog.photo(*id).is_some_and(|p| p.width > p.height)).unwrap();
    s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
    s.execute("crop.set", &json!({"rect": [0.1, 0.2, 0.7, 0.8]})).unwrap();
    s.execute("spot.add", &json!({"points": [[0.4, 0.5]], "size": 0.05, "mode": "heal"})).unwrap();
    s.execute("develop.set", &json!({"values": {"light.exposure": 0.5}})).unwrap();
    let src = (*s.develop_of(a).unwrap()).clone();
    s.execute("develop.copy", &json!({})).unwrap();

    s.execute("develop.paste", &json!({"ids": [b.0]})).unwrap();
    let d = s.develop_of(b).unwrap();
    assert_eq!(d.light.exposure, 0.5);
    assert!(d.crop.geometry.is_identity() && d.spots.is_empty(), "a plain paste carries no crop or Remove: {:?}", d.crop);

    let before: Vec<_> = [b, c2].iter().map(|id| (*s.develop_of(*id).unwrap()).clone()).collect();
    let r = s.execute("develop.paste", &json!({"ids": [b.0, c2.0], "groups": ["crop", "spots"]})).unwrap();
    assert_eq!(r["changed"], 2);
    for id in [b, c2] {
        let d = s.develop_of(id).unwrap();
        assert_eq!(d.crop.geometry, src.crop.geometry, "same shape: the same crop");
        assert_eq!(d.spots, src.spots);
    }
    s.execute("edit.undo", &json!({})).unwrap();
    for (id, was) in [b, c2].iter().zip(&before) {
        assert_eq!(*s.develop_of(*id).unwrap(), *was, "one undo step takes back the whole paste");
    }
}

/// A crop pasted (or synced) onto a photo of another shape keeps its aspect ratio, as in Lightroom,
/// instead of its normalized rectangle (which would stretch it).
#[test]
fn pasted_crop_keeps_its_aspect_on_a_photo_of_another_shape() {
    let mut s = demo();
    let (a, _, tall) = photos_by_shape(&mut s);
    s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
    // a square on the 3:2 landscape (6000 × 4000 nominal)
    s.execute("crop.set", &json!({"rect": [0.3, 0.2, 0.3 + 0.6 * 4.0 / 6.0, 0.8]})).unwrap();
    let src = crop_px(&s, a);
    assert!((src.aspect() - 1.0).abs() < 1e-6, "{src:?}");
    s.execute("develop.copy", &json!({})).unwrap();
    s.execute("develop.paste", &json!({"ids": [tall.0], "groups": ["crop"]})).unwrap();
    let r = crop_px(&s, tall);
    assert!((r.aspect() - 1.0).abs() < 1e-6, "the square stays square on the portrait photo: {r:?}");
    let d = s.develop_of(tall).unwrap();
    let (w, h) = (s.catalog.photo(tall).unwrap().width as f64, s.catalog.photo(tall).unwrap().height as f64);
    assert!(d.crop.geometry.is_within_image(w, h));

    // Sync Settings with the crop does the same
    s.execute("develop.reset", &json!({"ids": [tall.0]})).unwrap();
    s.execute("library.select", &json!({"ids": [a.0, tall.0], "active": a.0})).unwrap();
    s.execute("develop.sync", &json!({"groups": ["crop"]})).unwrap();
    let r = crop_px(&s, tall);
    assert!((r.aspect() - 1.0).abs() < 1e-6, "sync: {r:?}");
}

/// The smallest crop, carried to a photo of another shape, isn't under the smallest one `crop.set`
/// allows there, and keeps its ratio.
#[test]
fn the_smallest_crop_carried_to_another_shape_is_one_crop_set_allows_there() {
    for via in ["develop.paste", "develop.sync", "develop.autoSync"] {
        let mut s = demo();
        let (a, _, tall) = photos_by_shape(&mut s);
        let auto = via == "develop.autoSync";
        s.execute("library.select", &json!({"ids": [a.0, tall.0], "active": a.0})).unwrap();
        s.execute("develop.autoSync", &json!({"on": auto})).unwrap();
        let half = lightcraft_geom::MIN_CROP_FRACTION / 2.0;
        s.execute("crop.set", &json!({"rect": [0.5 - half, 0.5 - half, 0.5 + half, 0.5 + half]})).unwrap();
        match via {
            "develop.paste" => {
                s.execute("develop.copy", &json!({})).unwrap();
                s.execute(via, &json!({"ids": [tall.0], "groups": ["crop"]})).unwrap();
            }
            "develop.sync" => drop(s.execute(via, &json!({"groups": ["crop"]})).unwrap()),
            _ => {}
        }
        let (src, r) = (crop_px(&s, a), crop_px(&s, tall));
        assert!((r.aspect() - src.aspect()).abs() < 1e-6, "{via}: {r:?} from {src:?}");
        let rect = s.develop_of(tall).unwrap().crop.geometry.rect;
        s.execute("develop.autoSync", &json!({"on": false})).unwrap();
        s.execute("library.select", &json!({"ids": [tall.0]})).unwrap();
        let set = s.execute("crop.set", &json!({"rect": [rect.x0, rect.y0, rect.x1, rect.y1]}));
        assert!(set.is_ok(), "{via}: {r:?}: {set:?}");
    }
}

fn near(r: lightcraft_geom::Rect, want: [f64; 4]) -> bool {
    [r.x0, r.y0, r.x1, r.y1].iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-6)
}

/// Review of #3056: a 3:2 lock chosen on a 3:2 photo crops nothing, yet it is a lock: pasted onto a
/// portrait photo it gives a centred 3:2 crop and keeps the lock, while an "Original" lock takes the
/// portrait's own shape (and becomes its Original lock).
#[test]
fn pasted_crop_keeps_an_explicit_aspect_lock_that_crops_nothing() {
    let mut s = demo();
    let (a, _, tall) = photos_by_shape(&mut s);
    s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
    s.execute("crop.aspect", &json!({"aspect": "3x2"})).unwrap();
    let d = s.develop_of(a).unwrap();
    assert_eq!((d.crop.geometry.rect, d.crop.aspect), (lightcraft_geom::Rect::UNIT, Some((300, 200))), "3:2 on 6000 × 4000");
    s.execute("develop.copy", &json!({})).unwrap();
    s.execute("develop.paste", &json!({"ids": [tall.0], "groups": ["crop"]})).unwrap();
    let d = s.develop_of(tall).unwrap();
    assert!(near(d.crop.geometry.rect, [0.0, 1.0 / 3.6, 1.0, 1.0 - 1.0 / 3.6]), "a centred 3:2 band: {:?}", d.crop);
    assert_eq!(d.crop.aspect, Some((300, 200)), "the lock is kept");
    assert!((crop_px(&s, tall).aspect() - 1.5).abs() < 1e-9);

    s.execute("crop.aspect", &json!({"aspect": "original"})).unwrap();
    assert_eq!(s.develop_of(a).unwrap().crop.aspect, Some((600_000, 400_000)));
    s.execute("develop.copy", &json!({})).unwrap();
    s.execute("develop.paste", &json!({"ids": [tall.0], "groups": ["crop"]})).unwrap();
    let d = s.develop_of(tall).unwrap();
    assert_eq!((d.crop.geometry.rect, d.crop.aspect), (lightcraft_geom::Rect::UNIT, Some((400_000, 600_000))), "Original: the whole portrait");

    // a size whose edge rounds to a last bit under 1 (4024 × 1/4024): still the whole photo, not a crop
    let odd = lightcraft_catalog::PhotoId(s.catalog.photos().map(|p| p.id.0).max().unwrap() + 1);
    let source = lightcraft_catalog::Source::File { path: "odd.jpg".into() };
    let photo = lightcraft_catalog::Photo::new(odd, source, "odd.jpg", "JPEG", 6048, 4024, "");
    s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    s.execute("develop.paste", &json!({"ids": [odd.0], "groups": ["crop"]})).unwrap();
    let photo = s.catalog.photo(odd).unwrap();
    assert_eq!(photo.develop.crop.aspect, Some((604_800, 402_400)), "its own Original lock");
    assert!(!photo.is_cropped(), "{:?}", photo.develop.crop);
}

/// Review of #3056: a ratio given in numbers is a fixed one also when they are the photo's own size. It
/// stays that ratio on a photo of another shape, also carried on from a photo of exactly that size.
#[test]
fn a_ratio_of_a_photos_own_size_stays_that_ratio_on_another_shape() {
    for via in ["develop.paste", "develop.sync", "develop.autoSync"] {
        for through_middle in [false, true] {
            for as_text in [false, true] {
                let mut s = demo();
                let (a, _, tall) = photos_by_shape(&mut s);
                let (w, h) = s.catalog.photo(a).map(|p| (p.width, p.height)).unwrap();
                // half the size of `a`: the ratio is another photo's own size, not its own
                let small = lightcraft_catalog::PhotoId(s.catalog.photos().map(|p| p.id.0).max().unwrap() + 1);
                let source = lightcraft_catalog::Source::File { path: "small.jpg".into() };
                let photo = lightcraft_catalog::Photo::new(small, source, "small.jpg", "JPEG", w / 2, h / 2, "");
                s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
                let route = if through_middle { vec![small, a, tall] } else { vec![a, tall] };
                let ratio = if as_text { json!(format!("{w}x{h}")) } else { json!([w, h]) };

                let auto = via == "develop.autoSync";
                s.execute(
                    "library.select",
                    &json!({"ids": if auto { vec![route[0].0, route[1].0] } else { vec![route[0].0] }, "active": route[0].0}),
                )
                .unwrap();
                if auto {
                    s.execute(via, &json!({"on": true})).unwrap();
                }
                s.execute("crop.aspect", &json!({"aspect": ratio})).unwrap();
                if auto {
                    s.execute(via, &json!({"on": false})).unwrap();
                }
                for hop in route.windows(2).skip(usize::from(auto)) {
                    s.execute("library.select", &json!({"ids": [hop[0].0]})).unwrap();
                    if via == "develop.sync" {
                        s.execute("library.select", &json!({"ids": [hop[0].0, hop[1].0], "active": hop[0].0})).unwrap();
                        s.execute(via, &json!({"groups": ["crop"]})).unwrap();
                    } else {
                        s.execute("develop.copy", &json!({})).unwrap();
                        s.execute("develop.paste", &json!({"ids": [hop[1].0], "groups": ["crop"]})).unwrap();
                    }
                }
                let case = format!("{via}, {ratio}, through a photo of that size: {through_middle}");
                let own = f64::from(w) / f64::from(h);
                let (lw, lh) = s.develop_of(tall).unwrap().crop.aspect.unwrap();
                assert!((f64::from(lw) / f64::from(lh) - own).abs() < 1e-9, "{case}: locked to {lw}:{lh}");
                assert!((crop_px(&s, tall).aspect() - own).abs() < 1e-6, "{case}: {:?}", crop_px(&s, tall));
            }
        }
    }
}

/// The same through a crop suggestion on an untouched photo: numbers are a fixed ratio also when they are the photo's
/// own size, and only `"original"` takes the shape of the photo it is pasted on.
#[test]
fn a_suggestions_initial_aspect_keeps_its_meaning_on_another_shape() {
    let mut s = demo();
    let (a, _, tall) = photos_by_shape(&mut s);
    let size = |s: &Session, id| s.catalog.photo(id).map(|p| (p.width, p.height)).unwrap();
    let (w, h) = size(&s, a);
    let (tw, th) = size(&s, tall);
    for (initial, want) in [(json!([w, h]), f64::from(w) / f64::from(h)), (json!("original"), f64::from(tw) / f64::from(th))] {
        s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
        let mut choice = s.execute("crop.suggest", &json!({"aspect": [w, h], "maxTrim": 0.65})).unwrap()["suggestions"][0].clone();
        choice["initialAspect"] = initial.clone();
        s.execute("crop.applySuggestion", &choice).unwrap();
        s.execute("develop.copy", &json!({})).unwrap();
        s.execute("develop.paste", &json!({"ids": [tall.0], "groups": ["crop"]})).unwrap();
        let (lw, lh) = s.develop_of(tall).unwrap().crop.aspect.unwrap();
        assert!((f64::from(lw) / f64::from(lh) - want).abs() < 1e-9, "{initial}: locked to {lw}:{lh}");
        assert!((crop_px(&s, tall).aspect() - want).abs() < 1e-6, "{initial}: {:?}", crop_px(&s, tall));
        for id in [a, tall] {
            s.execute("develop.reset", &json!({"ids": [id.0]})).unwrap();
        }
    }
}

/// The Crop group carries the orientation: the target's shape is the one it has after the paste. A
/// crop from a landscape photo turned upright lands as it is on another landscape photo (turned
/// upright by the same paste), not refitted to the target's old landscape shape.
#[test]
fn pasted_crop_refits_to_the_orientation_it_carries() {
    let mut s = demo();
    let (a, b, _) = photos_by_shape(&mut s);
    s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
    s.execute("photo.rotateRight", &json!({"ids": [a.0]})).unwrap();
    // a square on the upright 4000 × 6000 frame
    s.execute("crop.set", &json!({"rect": [0.2, 0.1, 0.8, 0.5]})).unwrap();
    let src = s.develop_of(a).unwrap();
    assert!(src.orientation.swaps_axes());
    assert!((crop_px(&s, a).aspect() - 1.0).abs() < 1e-9);
    s.execute("develop.copy", &json!({})).unwrap();
    s.execute("develop.paste", &json!({"ids": [b.0], "groups": ["crop"]})).unwrap();
    let d = s.develop_of(b).unwrap();
    assert_eq!(d.orientation, src.orientation);
    assert_eq!(d.crop, src.crop, "same shape once turned: the crop as it is");
}

/// Paste Settings from Previous refits a crop as Paste does.
#[test]
fn paste_from_previous_refits_the_crop() {
    let mut s = demo();
    let (a, _, tall) = photos_by_shape(&mut s);
    s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
    s.execute("crop.set", &json!({"rect": [0.3, 0.2, 0.7, 0.8]})).unwrap();
    s.execute("library.select", &json!({"ids": [tall.0]})).unwrap();
    s.execute("develop.pastePrevious", &json!({"groups": ["crop"]})).unwrap();
    let r = crop_px(&s, tall);
    assert!((r.aspect() - 1.0).abs() < 1e-6, "the square stays square: {r:?}");
}

/// Auto Sync carries a crop as Sync Settings does: refitted to each photo's shape, not as the same
/// normalized rectangle (which stretches it).
#[test]
fn auto_sync_refits_a_crop_like_sync() {
    let crop_of_tall = |auto: bool| {
        let mut s = demo();
        let (a, _, tall) = photos_by_shape(&mut s);
        s.execute("library.select", &json!({"ids": [a.0, tall.0], "active": a.0})).unwrap();
        if auto {
            s.execute("develop.autoSync", &json!({"on": true})).unwrap();
        }
        s.execute("crop.set", &json!({"rect": [0.3, 0.2, 0.7, 0.8]})).unwrap();
        if !auto {
            s.execute("develop.sync", &json!({"groups": ["crop"]})).unwrap();
        }
        (s.develop_of(tall).unwrap().crop, crop_px(&s, tall))
    };
    let (synced, auto) = (crop_of_tall(false), crop_of_tall(true));
    assert!((auto.1.aspect() - 1.0).abs() < 1e-6, "the square stays square: {:?}", auto.1);
    assert_eq!(auto.0, synced.0);
}

#[test]
fn auto_sync_refits_a_crop_when_only_the_lock_changes() {
    for aspect in ["3x2", "current"] {
        let mut s = demo();
        let (a, _, tall) = photos_by_shape(&mut s);
        s.execute("library.select", &json!({"ids": [a.0, tall.0], "active": a.0})).unwrap();
        if aspect == "current" {
            s.execute("crop.set", &json!({"rect": [0.3, 0.2, 0.7, 0.8]})).unwrap();
        }
        let before = s.develop_of(a).unwrap().crop.geometry;
        s.execute("develop.autoSync", &json!({"on": true})).unwrap();
        s.execute("crop.aspect", &json!({"aspect": aspect})).unwrap();
        let active = s.develop_of(a).unwrap().crop;
        assert_eq!(active.geometry, before);
        let target = s.develop_of(tall).unwrap().crop;
        assert_eq!(target.aspect, active.aspect);
        let (w, h) = target.aspect.unwrap();
        let r = crop_px(&s, tall);
        assert!((r.aspect() - w as f64 / h as f64).abs() < 1e-6, "{aspect}: {r:?} under {w}:{h}");
        let c = target.geometry.rect.center();
        let centre = lightcraft_geom::Rect::UNIT.center();
        assert!((c.x - centre.x).abs() < 1e-6 && (c.y - centre.y).abs() < 1e-6);
    }
}

#[test]
fn auto_sync_lock_only_fits_the_straightened_target() {
    let mut s = demo();
    let (a, _, tall) = photos_by_shape(&mut s);
    s.execute("library.select", &json!({"ids": [tall.0]})).unwrap();
    s.execute("crop.straighten", &json!({"angle": 10.0})).unwrap();
    let before = s.develop_of(tall).unwrap().crop.geometry;
    s.execute("library.select", &json!({"ids": [a.0, tall.0], "active": a.0})).unwrap();
    let active = active_dev(&s).crop.geometry;
    assert_ne!(before.angle, active.angle);
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    s.execute("crop.aspect", &json!({"aspect": "3x2"})).unwrap();
    assert_eq!(active_dev(&s).crop.geometry, active);
    let target = s.develop_of(tall).unwrap();
    let (w, h) = s.oriented_dims(tall, target.orientation).unwrap();
    let g = target.crop.geometry;
    assert_eq!(target.crop.aspect, active_dev(&s).crop.aspect);
    assert_eq!(g.angle, before.angle);
    assert!(g.is_within_image(w, h), "{g:?}");
    assert!((g.rect_px(w, h).aspect() - 3.0 / 2.0).abs() < 1e-6);
}

/// Locking a crop Auto Sync has already carried to every photo (the lock button locks it as it is)
/// leaves each photo's crop where it is.
#[test]
fn auto_sync_lock_keeps_a_carried_crop_that_already_has_its_shape() {
    let mut s = demo();
    let (a, b, tall) = photos_by_shape(&mut s);
    s.execute("library.select", &json!({"ids": [a.0, b.0, tall.0], "active": a.0})).unwrap();
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    s.execute("crop.set", &json!({"rect": [0.3, 0.2, 0.7, 0.8]})).unwrap();
    let carried = [b, tall].map(|x| s.develop_of(x).unwrap().crop.geometry);
    s.execute("crop.aspect", &json!({"aspect": "toggle"})).unwrap();
    let lock = active_dev(&s).crop.aspect;
    assert!(lock.is_some());
    for (x, before) in [b, tall].into_iter().zip(carried) {
        let crop = s.develop_of(x).unwrap().crop;
        assert_eq!(crop.aspect, lock);
        assert_eq!(crop.geometry, before);
    }
}

/// A lock taken from a small photo's crop (`toggle` rounds it to hundredths of that photo's
/// pixels) also leaves a larger photo's carried crop where it is, and moving the crop then carries it
/// as it is: on the larger photo the rounded shape would stick out at the top and be moved down.
#[test]
fn auto_sync_lock_keeps_a_carried_crop_on_a_photo_of_another_resolution() {
    let mut s = demo();
    let (_, big, _) = photos_by_shape(&mut s);
    let small = lightcraft_catalog::PhotoId(s.catalog.photos().map(|p| p.id.0).max().unwrap() + 1);
    let photo =
        lightcraft_catalog::Photo::new(small, lightcraft_catalog::Source::File { path: "small.jpg".into() }, "small.jpg", "JPEG", 600, 400, "");
    s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    s.execute("library.select", &json!({"ids": [small.0, big.0], "active": small.0})).unwrap();
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    // 450 × 30.006 pixels here; the lock keeps 450 × 30.01
    s.execute("crop.set", &json!({"rect": [0.1, 0.0, 0.85, 0.075015]})).unwrap();
    let carried = s.develop_of(big).unwrap().crop.geometry;
    s.execute("crop.aspect", &json!({"aspect": "toggle"})).unwrap();
    let crop = s.develop_of(big).unwrap().crop;
    assert!(crop.aspect.is_some());
    assert_eq!(crop.aspect, active_dev(&s).crop.aspect);
    assert_eq!(crop.geometry, carried);
    s.execute("crop.set", &json!({"rect": [0.05, 0.0, 0.8, 0.075015]})).unwrap();
    assert_eq!(s.develop_of(big).unwrap().crop, active_dev(&s).crop);
}

/// An Original lock is each photo's own shape: a target's crop of the active photo's shape doesn't
/// have it, so it is fitted.
#[test]
fn auto_sync_of_an_original_lock_fits_a_crop_shaped_like_the_active_photo() {
    for aspect in ["original", "toggle"] {
        let mut s = demo();
        let (a, _, tall) = photos_by_shape(&mut s);
        s.execute("library.select", &json!({"ids": [tall.0]})).unwrap();
        s.execute("crop.aspect", &json!({"aspect": [3, 2]})).unwrap();
        s.execute("crop.aspect", &json!({"aspect": "free"})).unwrap();
        assert!((crop_px(&s, tall).aspect() - crop_px(&s, a).aspect()).abs() < 1e-9);
        s.execute("library.select", &json!({"ids": [a.0, tall.0], "active": a.0})).unwrap();
        s.execute("develop.autoSync", &json!({"on": true})).unwrap();
        s.execute("crop.aspect", &json!({"aspect": aspect})).unwrap();
        let (w, h) = s.develop_of(tall).unwrap().crop.aspect.unwrap();
        assert!(w < h, "the portrait's own Original lock: {w}:{h}");
        let r = crop_px(&s, tall);
        assert!((r.aspect() - w as f64 / h as f64).abs() < 1e-6, "{aspect}: {r:?} under {w}:{h}");
    }
}

/// Nor is it the active photo's shape where the two are nearly alike and the active photo is small.
/// A lock that isn't the active crop's shape (settings JSON) is fitted as well.
#[test]
fn auto_sync_of_a_lock_fits_a_crop_that_only_has_the_active_crops_shape() {
    for lock in [None, Some([1600, 900])] {
        let mut s = demo();
        let next = s.catalog.photos().map(|p| p.id.0).max().unwrap() + 1;
        let [small, big] = [(next, 60, 40), (next + 1, 6000, 4001)].map(|(id, w, h)| {
            let (id, name) = (lightcraft_catalog::PhotoId(id), format!("{id}.jpg"));
            let source = lightcraft_catalog::Source::File { path: name.clone() };
            let photo = lightcraft_catalog::Photo::new(id, source, &name, "JPEG", w, h, "");
            s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
            id
        });
        s.execute("library.select", &json!({"ids": [big.0]})).unwrap();
        s.execute("crop.set", &json!({"rect": [0.1, 0.1, 0.9, 0.1 + 3200.0 / 4001.0]})).unwrap();
        assert!((crop_px(&s, big).aspect() - 1.5).abs() < 1e-9);
        s.execute("library.select", &json!({"ids": [small.0, big.0], "active": small.0})).unwrap();
        s.execute("develop.autoSync", &json!({"on": true})).unwrap();
        match lock {
            None => s.execute("crop.aspect", &json!({"aspect": "original"})),
            Some(lock) => s.execute("develop.merge", &json!({"settings": {"crop": {"aspect": lock}}})),
        }
        .unwrap();
        assert_eq!(crop_px(&s, small).aspect(), 1.5, "only the lock travelled");
        let (w, h) = s.develop_of(big).unwrap().crop.aspect.unwrap();
        let r = crop_px(&s, big);
        assert!((r.aspect() - w as f64 / h as f64).abs() < 1e-6, "{lock:?}: {r:?} under {w}:{h}");
    }
}

#[test]
fn auto_sync_toggle_centres_the_target_then_preserves_its_geometry_on_unlock() {
    let mut s = demo();
    let (a, _, tall) = photos_by_shape(&mut s);
    s.execute("library.select", &json!({"ids": [a.0, tall.0], "active": a.0})).unwrap();
    s.execute("crop.set", &json!({"rect": [0.1, 0.2, 0.5, 0.8]})).unwrap();
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    s.execute("crop.aspect", &json!({"aspect": "toggle"})).unwrap();
    let locked = s.develop_of(tall).unwrap().crop;
    assert!(locked.aspect.is_some());
    assert!((crop_px(&s, tall).aspect() - crop_px(&s, a).aspect()).abs() < 1e-6);
    s.execute("crop.aspect", &json!({"aspect": "toggle"})).unwrap();
    let unlocked = s.develop_of(tall).unwrap().crop;
    assert!(unlocked.aspect.is_none());
    assert_eq!(unlocked.geometry, locked.geometry);
    let c = locked.geometry.rect.center();
    let centre = lightcraft_geom::Rect::UNIT.center();
    assert!((c.x - centre.x).abs() < 1e-6 && (c.y - centre.y).abs() < 1e-6, "{c:?}");
}

/// A new crop rect on the active photo goes over with its angle (issue #5909) and is refitted to a
/// photo of another shape, staying inside it.
#[test]
fn auto_sync_of_a_crop_rect_refits_it_with_its_angle_onto_another_shape() {
    let mut s = demo();
    let (a, b, tall) = photos_by_shape(&mut s);
    for (id, angle) in [(b, 5.0), (tall, -3.0)] {
        s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
        s.execute("crop.straighten", &json!({"angle": angle})).unwrap();
    }
    s.execute("library.select", &json!({"ids": [a.0, b.0, tall.0], "active": a.0})).unwrap();
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    s.execute("crop.set", &json!({"rect": [0.3, 0.2, 0.7, 0.8]})).unwrap();
    let src = s.develop_of(a).unwrap().crop.geometry;
    assert_eq!(src.angle, 0.0);
    let d = s.develop_of(b).unwrap();
    assert_eq!(d.crop.geometry, src, "same shape: the rect with its angle");
    let d = s.develop_of(tall).unwrap();
    assert_eq!(d.crop.geometry.angle, src.angle, "the portrait takes the active photo's angle");
    let p = s.catalog.photo(tall).unwrap();
    assert!(d.crop.geometry.is_within_image(p.width as f64, p.height as f64), "{:?}", d.crop.geometry);
    let r = crop_px(&s, tall);
    assert!((r.aspect() - 1.0).abs() < 1e-6, "the square, refitted onto the portrait: {r:?}");
}

/// Review of #3056: dragging one edge changes one leaf of the rect. A photo of another shape takes
/// the active photo's whole crop refitted, not its own rect with that edge spliced in.
#[test]
fn auto_sync_of_one_crop_edge_refits_the_whole_crop_onto_another_shape() {
    let mut s = demo();
    let (a, _, tall) = photos_by_shape(&mut s);
    s.execute("library.select", &json!({"ids": [tall.0]})).unwrap();
    s.execute("crop.set", &json!({"rect": [0.1, 0.1, 0.9, 0.9], "angle": -3.0})).unwrap();
    s.execute("library.select", &json!({"ids": [a.0, tall.0], "active": a.0})).unwrap();
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    s.execute("crop.set", &json!({"rect": [0.0, 0.0, 0.6, 1.0]})).unwrap();
    let (src, r) = (crop_px(&s, a), crop_px(&s, tall));
    assert!((r.aspect() - src.aspect()).abs() < 1e-6, "the active crop's shape: {src:?} vs {r:?}");
    assert_eq!(s.develop_of(tall).unwrap().crop.geometry.angle, s.develop_of(a).unwrap().crop.geometry.angle, "with its angle (#5909)");
}

/// A new angle on the active photo (its crop still fits, so only the angle changes) goes over with
/// the active rect (issue #5909); each photo keeps its own aspect lock, which the edit didn't change,
/// and the rect takes that lock's shape, on a photo of the active one's shape too (issue #6238).
#[test]
fn auto_sync_of_a_crop_angle_brings_the_active_rect_and_keeps_each_photos_lock() {
    let mut s = demo();
    let (a, b, tall) = photos_by_shape(&mut s);
    let dims = |s: &Session, id: lightcraft_catalog::PhotoId| s.catalog.photo(id).map(|p| (p.width, p.height));
    let square = s
        .visible_cloned()
        .into_iter()
        .find(|id| ![a, b, tall].contains(id) && dims(&s, *id) == dims(&s, a))
        .expect("the demo library has another photo of a's size");
    assert!(dims(&s, a).is_some_and(|(w, h)| w != h), "a 1:1 lock must differ from the active photo's shape");
    s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
    s.execute("crop.set", &json!({"rect": [0.35, 0.35, 0.65, 0.65]})).unwrap();
    s.execute("library.select", &json!({"ids": [b.0]})).unwrap();
    s.execute("crop.set", &json!({"rect": [0.15, 0.15, 0.5, 0.6]})).unwrap();
    s.execute("library.select", &json!({"ids": [tall.0]})).unwrap();
    s.execute("crop.aspect", &json!({"aspect": "4x5"})).unwrap();
    s.execute("library.select", &json!({"ids": [square.0]})).unwrap();
    s.execute("crop.aspect", &json!({"aspect": "1x1"})).unwrap();
    let before: Vec<_> = [b, tall, square].iter().map(|id| s.develop_of(*id).unwrap().crop).collect();
    assert_eq!(before[1].aspect, Some((400, 500)));
    s.execute("library.select", &json!({"ids": [a.0, b.0, tall.0, square.0], "active": a.0})).unwrap();
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    let rect = s.develop_of(a).unwrap().crop.geometry.rect;
    s.execute("crop.straighten", &json!({"angle": 3.0})).unwrap();
    assert_eq!(s.develop_of(a).unwrap().crop.geometry.rect, rect, "the small crop still fits: only the angle changed");
    for (id, was) in [b, tall, square].iter().zip(&before) {
        let d = s.develop_of(*id).unwrap();
        assert_eq!(d.crop.geometry.angle, 3.0, "the angle is synced");
        assert_eq!(d.crop.aspect, was.aspect, "its own lock");
    }
    assert_eq!(s.develop_of(b).unwrap().crop.geometry.rect, rect, "same shape: the active rect");
    for (id, lock) in [(tall, 4.0 / 5.0), (square, 1.0)] {
        let r = crop_px(&s, id);
        assert!((r.aspect() - lock).abs() < 1e-3, "the rect takes the photo's own lock {lock}: {r:?}");
        let d = s.develop_of(id).unwrap();
        let (w, h) = s.oriented_dims(id, d.orientation).unwrap();
        assert!(d.crop.geometry.is_within_image(w, h), "inside the turned photo: {r:?}");
    }
}

/// A new rect on the active photo, whether it is unlocked or locked to a ratio of its own, goes over
/// to a photo locked to 4:5 as a 4:5 rect, and that photo stays locked to 4:5 (issue #6238).
#[test]
fn auto_sync_of_a_crop_rect_takes_the_shape_of_the_lock_the_photo_keeps() {
    for active_lock in [None, Some("3x2")] {
        let mut s = demo();
        let (a, b, tall) = photos_by_shape(&mut s);
        for id in [b, tall] {
            s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
            s.execute("crop.aspect", &json!({"aspect": [4, 5]})).unwrap();
        }
        s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
        if let Some(lock) = active_lock {
            s.execute("crop.aspect", &json!({"aspect": lock})).unwrap();
        }
        let before: Vec<_> = [b, tall].iter().map(|id| s.develop_of(*id).unwrap().crop).collect();
        s.execute("library.select", &json!({"ids": [a.0, b.0, tall.0], "active": a.0})).unwrap();
        s.execute("develop.autoSync", &json!({"on": true})).unwrap();
        s.execute("crop.set", &json!({"rect": [0.3, 0.3, 0.7, 0.7]})).unwrap();
        assert!((crop_px(&s, a).aspect() - 4.0 / 5.0).abs() > 0.1, "the active crop has another shape");
        for (id, was) in [b, tall].iter().zip(&before) {
            let crop = s.develop_of(*id).unwrap().crop;
            assert_ne!(crop.geometry.rect, was.geometry.rect, "{active_lock:?}: the rect is synced");
            assert_eq!(crop.aspect, was.aspect, "{active_lock:?}: its own lock");
            let r = crop_px(&s, *id);
            assert!((r.aspect() - 4.0 / 5.0).abs() < 1e-3, "{active_lock:?}: a rect of that lock's ratio: {r:?}");
        }
    }
}

/// A crop of no size (or a hair wide), as a sidecar can set it, made the render's
/// samplers read at infinite coordinates and its blurs ask for sigmas of millions of pixels: with a
/// healing spot and masks on, render workers panicked (an i32 square in the blur, a bilinear
/// neighbour past isize::MAX). Such a photo renders, quickly.
#[test]
fn degenerate_crops_render_with_spots_and_masks() {
    for rect in [[0.5, 0.5, 0.5, 0.5], [0.0, 0.0, 1e-9, 1.0]] {
        let mut s = demo();
        let id = s.active().unwrap();
        s.execute("spot.add", &json!({"points": [[0.5, 0.5]], "size": 0.2, "mode": "heal"})).unwrap();
        s.execute("mask.add", &json!({"kind": "radial", "rx": 0.3, "ry": 0.3})).unwrap();
        s.execute("mask.add", &json!({"kind": "linear"})).unwrap();
        s.execute("develop.set", &json!({"control": "effects.clarity", "value": 80})).unwrap();
        s.execute("develop.set", &json!({"control": "effects.dehaze", "value": 50})).unwrap();
        set_crop_unchecked(&mut s, rect, 30.0);
        // Measure the degenerate render, not procedural demo generation. Load exactly the
        // source level this crop requests; keep the original photo, effects and output size.
        let level = s.render_job(id, 700, 450, false, true).unwrap().level;
        let source = s.source_now(id, level).unwrap();
        assert!(source.width > 0 && source.height > 0);
        assert!(s.media.has_source(id, level), "the timed render must reuse the prepared source");
        let t = std::time::Instant::now();
        let r = s.render_now(id, 700, 450).unwrap();
        assert!(r.image.width >= 1 && r.image.height >= 1, "{rect:?}");
        assert!(t.elapsed().as_secs_f64() < 60.0, "{rect:?}: {:?}", t.elapsed());
    }
}

/// Store a crop as a sidecar can, without `crop.set`'s minimum size, kept inside the turned photo.
fn set_crop_unchecked(s: &mut Session, [x0, y0, x1, y1]: [f64; 4], angle: f64) {
    let id = s.active().unwrap();
    let p = s.catalog.photo(id).unwrap();
    let (w, h) = (p.width as f64, p.height as f64);
    let mut d = active_dev(s);
    d.crop.geometry = lightcraft_geom::CropGeometry { rect: lightcraft_geom::Rect::new(x0, y0, x1, y1), angle }.constrained(w, h);
    s.set_develop(id, d, "Crop").unwrap();
}

/// `crop.rotateAspect` on a crop of no size took its aspect from 0/0 = NaN and stored a NaN crop
/// rectangle; it now falls back to the image's own aspect, a finite crop inside the image.
#[test]
fn rotate_aspect_of_degenerate_crop_stays_finite() {
    for rect in [[0.5, 0.5, 0.5, 0.5], [0.2, 0.2, 0.2, 0.8], [0.2, 0.2, 0.8, 0.2]] {
        let mut s = demo();
        set_crop_unchecked(&mut s, rect, 0.0);
        s.execute("crop.rotateAspect", &json!({})).unwrap();
        let r = active_dev(&s).crop.geometry.rect;
        assert!([r.x0, r.y0, r.x1, r.y1].iter().all(|v| v.is_finite()), "{rect:?}: {r:?}");
        assert!(r.width() > 0.0 && r.height() > 0.0, "{rect:?}: {r:?}");
        assert!(r.x0 >= 0.0 && r.y0 >= 0.0 && r.x1 <= 1.0 && r.y1 <= 1.0, "{rect:?}: {r:?}");
    }
}

/// `crop.set` with a huge rect shrank it by a scale of 0 (`inf * 0`) and stored a NaN crop. Their
/// maths overflow, so they fall back to a full-size crop and pass the minimum size.
#[test]
fn crop_set_huge_rect_stays_finite() {
    for rect in [[0.0, 0.0, 1e308, 1e308], [-1e308, -1e308, 1e308, 1e308]] {
        let mut s = demo();
        s.execute("crop.set", &json!({"rect": rect})).unwrap();
        let r = active_dev(&s).crop.geometry.rect;
        assert!([r.x0, r.y0, r.x1, r.y1].iter().all(|v| v.is_finite() && (-1e-6..=1.0 + 1e-6).contains(v)), "{rect:?}: {r:?}");
    }
}

/// `crop.set` took a crop of no size (or a sliver), and the next export wrote a 1×1 image (#1952).
/// It now refuses a crop smaller than a drag of the crop tool can make, and keeps the one it had.
/// A rect far wider than the photo is a sliver too once it is shrunk to fit inside it.
#[test]
fn crop_set_refuses_a_crop_smaller_than_the_tool_allows() {
    let mut s = demo();
    s.execute("crop.set", &json!({"rect": [0.1, 0.1, 0.9, 0.9]})).unwrap();
    let before = active_dev(&s).crop.geometry;
    for rect in [[0.5, 0.5, 0.5, 0.5], [0.2, 0.2, 0.2, 0.8], [0.2, 0.4, 0.8, 0.4], [0.0, 0.0, 1e-9, 1.0], [0.0, 0.0, 1e6, 1.0], [0.0, 0.0, 1.0, 1e6]]
    {
        let e = s.execute("crop.set", &json!({"rect": rect})).unwrap_err();
        assert!(e.to_string().contains("smaller"), "{rect:?}: {e}");
        assert_eq!(active_dev(&s).crop.geometry, before, "{rect:?}");
    }
    s.execute("crop.set", &json!({"rect": [0.45, 0.45, 0.55, 0.55]})).unwrap();
    assert_eq!(active_dev(&s).crop.geometry.rect, lightcraft_geom::Rect::new(0.45, 0.45, 0.55, 0.55));
}

/// `mask.move` with a delta near `i64::MAX` overflowed `index + delta` (a panic wherever overflow
/// checks are on); extreme deltas and indices now move the mask to the bottom or the top.
#[test]
fn mask_move_with_extreme_deltas() {
    let mut s = demo();
    for kind in ["linear", "radial", "brush"] {
        s.execute("mask.add", &json!({"kind": kind})).unwrap();
    }
    let ids = |s: &Session| active_dev(s).masks.iter().map(|m| m.id).collect::<Vec<_>>();
    let [a, b, c] = ids(&s)[..] else { panic!("{:?}", ids(&s)) };
    s.execute("mask.move", &json!({"id": b, "delta": i64::MAX})).unwrap();
    assert_eq!(ids(&s), [a, c, b], "to the bottom");
    s.execute("mask.move", &json!({"id": b, "delta": i64::MIN})).unwrap();
    assert_eq!(ids(&s), [b, a, c], "to the top");
    s.execute("mask.move", &json!({"id": c, "to": i64::MIN})).unwrap();
    assert_eq!(ids(&s), [c, b, a]);
    s.execute("mask.move", &json!({"id": c, "to": i64::MAX})).unwrap();
    assert_eq!(ids(&s), [b, a, c]);
}

#[test]
fn masks_reorder_and_duplicate_and_invert() {
    let mut s = demo();
    for kind in ["linear", "radial", "brush"] {
        s.execute("mask.add", &json!({"kind": kind})).unwrap();
    }
    let ids = |s: &Session| active_dev(s).masks.iter().map(|m| m.id).collect::<Vec<_>>();
    let [a, b, c] = ids(&s)[..] else { panic!("{:?}", ids(&s)) };
    s.execute("mask.move", &json!({"id": c, "to": 0})).unwrap();
    assert_eq!(ids(&s), [c, a, b]);
    s.execute("mask.move", &json!({"id": c, "delta": 1})).unwrap();
    assert_eq!(ids(&s), [a, c, b]);
    s.execute("mask.move", &json!({"id": a, "delta": -5})).unwrap();
    assert_eq!(ids(&s), [a, c, b], "clamped at the top");
    assert!(s.execute("mask.move", &json!({"id": a})).is_err());
    // one undo step per move
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(ids(&s), [c, a, b]);
    // duplicate and invert: right after the original, inverted, selected
    let r = s.execute("mask.duplicate", &json!({"id": a, "invert": true})).unwrap();
    let copy = r["activeMask"].as_u64().unwrap() as u32;
    let d = active_dev(&s);
    let pos = d.masks.iter().position(|m| m.id == copy).unwrap();
    assert_eq!(d.masks[pos - 1].id, a);
    assert!(d.masks[pos].invert && !d.masks[pos - 1].invert);
    assert_eq!(d.masks[pos].components, d.masks[pos - 1].components);
    assert_eq!(s.active_mask, Some(copy));
}

#[test]
fn before_is_the_import_state_and_can_be_set_copied_and_swapped() {
    let mut s = demo();
    let id = s.active().unwrap();
    let import = s.catalog.photo(id).unwrap().import_defaults();
    s.execute("develop.set", &json!({"values": {"light.exposure": 1.5}})).unwrap();
    s.execute("crop.set", &json!({"rect": [0.1, 0.1, 0.9, 0.9]})).unwrap();
    let before = |s: &Session| s.before_settings(s.catalog.photo(s.active().unwrap()).unwrap());
    // default: the import state, with the current crop so both sides line up
    let b = before(&s);
    assert_eq!(b.light.exposure, import.light.exposure);
    assert_eq!(b.crop, active_dev(&s).crop);
    // from the current settings, then a history step
    s.execute("beforeAfter.copyAfterToBefore", &json!({})).unwrap();
    assert_eq!(before(&s).light.exposure, 1.5);
    s.execute("develop.set", &json!({"values": {"light.exposure": -1.0}})).unwrap();
    let steps = s.catalog.photo(id).unwrap().history.len();
    let r = s.execute("beforeAfter.setBefore", &json!({"source": "history", "index": steps - 1})).unwrap();
    assert_eq!(r["before"], "custom");
    assert_eq!(before(&s).light.exposure, -1.0);
    assert!(s.execute("beforeAfter.setBefore", &json!({"source": "history", "index": 999})).is_err());
    // swap: the photo gets the before settings, the before side the old current ones
    s.execute("beforeAfter.setBefore", &json!({"source": "import"})).unwrap();
    s.execute("beforeAfter.swap", &json!({})).unwrap();
    assert_eq!(active_dev(&s).light.exposure, import.light.exposure);
    assert_eq!(before(&s).light.exposure, -1.0);
    // copy before → after is one undoable edit
    s.execute("beforeAfter.copyBeforeToAfter", &json!({})).unwrap();
    assert_eq!(active_dev(&s).light.exposure, -1.0);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(active_dev(&s).light.exposure, import.light.exposure);
    // the before render follows (the render key changes with the before settings)
    let k1 = s.render_job(id, 64, 64, true, true).unwrap().key;
    s.execute("beforeAfter.resetBefore", &json!({})).unwrap();
    let k2 = s.render_job(id, 64, 64, true, true).unwrap().key;
    assert_ne!(k1, k2);
}

/// Two versions can have one name (made from two steps called "Exposure"): `index` sets the one that was picked.
#[test]
fn before_can_be_set_from_a_version_whose_name_another_one_has() {
    let mut s = demo();
    for exposure in [1.0, 2.0] {
        s.execute("develop.set", &json!({"values": {"light.exposure": exposure}})).unwrap();
        s.execute("version.create", &json!({"name": "Exposure"})).unwrap();
    }
    let before = |s: &Session| s.before_settings(s.catalog.photo(s.active().unwrap()).unwrap()).light.exposure;
    for (index, exposure) in [(json!(1), 2.0), (json!(0), 1.0), (json!(1.0), 2.0)] {
        s.execute("beforeAfter.setBefore", &json!({"source": "version", "index": index})).unwrap();
        assert_eq!(before(&s), exposure);
    }
    // an index that names no version is refused, whatever name comes with it
    for index in [json!(2), json!("1")] {
        assert!(s.execute("beforeAfter.setBefore", &json!({"source": "version", "index": index, "name": "Exposure"})).is_err());
    }
    s.execute("beforeAfter.setBefore", &json!({"source": "version", "name": "Exposure"})).unwrap();
    assert_eq!(before(&s), 1.0, "by name alone: the first one called so");
}

/// Copy Before to After and Swap give the photo what the Before side shows: the before settings in
/// the photo's current crop and rotation, also when the Before was chosen before the photo was cropped.
#[test]
fn copying_or_swapping_the_before_settings_keeps_the_crop_and_rotation() {
    for (command, custom_before) in [("beforeAfter.copyBeforeToAfter", false), ("beforeAfter.swap", false), ("beforeAfter.copyBeforeToAfter", true)] {
        let mut s = demo();
        let import = s.catalog.photo(s.active().unwrap()).unwrap().import_defaults();
        s.execute("develop.set", &json!({"values": {"light.exposure": 1.5}})).unwrap();
        if custom_before {
            s.execute("beforeAfter.setBefore", &json!({"source": "current"})).unwrap();
        }
        s.execute("crop.set", &json!({"rect": [0.1, 0.1, 0.9, 0.7]})).unwrap();
        s.execute("photo.rotateRight", &json!({})).unwrap();
        s.execute("develop.set", &json!({"values": {"light.exposure": -1.0}})).unwrap();
        let edited = active_dev(&s);
        assert_ne!((edited.crop, edited.orientation), (import.crop, import.orientation), "{command}: cropped and rotated");
        s.execute(command, &json!({})).unwrap();
        let after = active_dev(&s);
        assert_eq!((after.crop, after.orientation), (edited.crop, edited.orientation), "{command}, custom before {custom_before}");
        let before_exposure = if custom_before { 1.5 } else { import.light.exposure };
        assert_eq!(after.light.exposure, before_exposure, "{command}: the before side's adjustments");
        if command == "beforeAfter.swap" {
            // (swapping back returns the edit, still in the same crop and rotation)
            s.execute(command, &json!({})).unwrap();
            let back = active_dev(&s);
            assert_eq!((back.crop, back.orientation, back.light.exposure), (edited.crop, edited.orientation, -1.0));
        }
    }
}

/// A preset made or updated from a photo that is not a negative leaves a negative converted;
/// Sync states the whole conversion, so it switches it off.
#[test]
fn presets_from_a_plain_photo_keep_a_negative_converted() {
    let mut s = demo();
    let ids: Vec<_> = s.visible().iter().copied().take(2).collect();
    let (negative, plain) = (ids[0], ids[1]);
    let converts = |s: &Session| s.develop_of(negative).unwrap().negative.enabled;
    s.execute("library.select", &json!({"ids": [negative], "active": negative})).unwrap();
    s.execute("develop.merge", &json!({"settings": {"negative": {"enabled": true}}})).unwrap();
    let from_negative = s.execute("preset.create", &json!({"name": "Film"})).unwrap()["id"].as_str().unwrap().to_string();

    s.execute("library.select", &json!({"ids": [plain], "active": plain})).unwrap();
    let from_plain = s.execute("preset.create", &json!({"name": "Plain"})).unwrap()["id"].as_str().unwrap().to_string();
    s.execute("preset.apply", &json!({"id": from_plain, "ids": [negative]})).unwrap();
    assert!(converts(&s), "a preset made from a plain photo");

    for update in [json!({"id": from_negative}), json!({"id": from_negative, "groups": ["negative", "light"]})] {
        s.execute("preset.update", &update).unwrap();
        s.execute("preset.apply", &json!({"id": from_negative, "ids": [negative]})).unwrap();
        assert!(converts(&s), "a preset updated from a plain photo: {update}");
    }

    s.execute("library.select", &json!({"ids": [plain, negative], "active": plain})).unwrap();
    s.execute("develop.sync", &json!({})).unwrap();
    assert!(!converts(&s), "sync");
}

#[test]
fn presets_versions_history_and_select_by() {
    let mut s = demo();
    s.execute("develop.set", &json!({"values": {"light.exposure": 0.5}})).unwrap();
    let pid = s.execute("preset.create", &json!({"name": "Warm", "groups": ["light"]})).unwrap()["id"].as_str().unwrap().to_string();
    let preset = |s: &Session| s.presets.iter().find(|p| p.id == pid).cloned().unwrap();
    s.execute("preset.rename", &json!({"id": pid, "name": "Warmer"})).unwrap();
    s.execute("preset.move", &json!({"id": pid, "group": "Mine"})).unwrap();
    assert_eq!((preset(&s).name.as_str(), preset(&s).group.as_str()), ("Warmer", "Mine"));
    // update keeps the preset's groups and takes the current values
    s.execute("develop.set", &json!({"values": {"light.exposure": 1.25, "color.vibrance": 40}})).unwrap();
    s.execute("preset.update", &json!({"id": pid})).unwrap();
    assert_eq!(preset(&s).settings["light"]["exposure"], 1.25);
    assert!(preset(&s).settings.get("color").is_none(), "only the groups it already had");
    let builtin = s.presets.iter().find(|p| p.builtin).unwrap().id.clone();
    assert!(s.execute("preset.rename", &json!({"id": builtin, "name": "x"})).is_err());
    // versions
    s.execute("version.create", &json!({"name": "A"})).unwrap();
    s.execute("version.rename", &json!({"index": 0, "name": "First"})).unwrap();
    s.execute("develop.set", &json!({"values": {"light.exposure": -2.0}})).unwrap();
    s.execute("version.update", &json!({"index": 0})).unwrap();
    let v = s.catalog.photo(s.active().unwrap()).unwrap().versions[0].clone();
    assert_eq!((v.name.as_str(), v.settings.light.exposure), ("First", -2.0));
    // history
    s.execute("history.clear", &json!({})).unwrap();
    let h = &s.catalog.photo(s.active().unwrap()).unwrap().history;
    assert_eq!(h.len(), 1);
    assert_eq!(h[0].settings.light.exposure, -2.0);
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.catalog.photo(s.active().unwrap()).unwrap().history.len() > 1, "undoable");
    // select by: the demo has rated and picked photos
    let vis = s.visible_cloned();
    let picks = vis.iter().filter(|id| s.catalog.photo(**id).unwrap().flag == lightcraft_catalog::Flag::Pick).count();
    let r = s.execute("library.selectBy", &json!({"flag": "pick"})).unwrap();
    assert_eq!(r["selected"].as_u64(), Some(picks as u64));
    assert!(picks > 0);
    let four = vis.iter().filter(|id| s.catalog.photo(**id).unwrap().rating >= 4).count();
    assert_eq!(s.execute("library.selectBy", &json!({"rating": 4})).unwrap()["selected"].as_u64(), Some(four as u64));
    let r = s.execute("library.selectBy", &json!({"rating": 0, "ratingOp": "eq", "add": true})).unwrap();
    assert!(r["selected"].as_u64().unwrap() >= four as u64);
    assert!(s.execute("library.selectBy", &json!({})).is_err());
    assert!(s.execute("library.selectBy", &json!({"label": "mauve"})).is_err());
}

#[test]
fn crop_aspect_lock_current_and_toggle() {
    let mut s = demo();
    s.execute("crop.set", &json!({"rect": [0.1, 0.2, 0.7, 0.6]})).unwrap();
    let rect = active_dev(&s).crop.geometry.rect;
    s.execute("crop.aspect", &json!({"aspect": "toggle"})).unwrap();
    let d = active_dev(&s);
    assert_eq!(d.crop.geometry.rect, rect, "locking keeps the rectangle");
    let (aw, ah) = d.crop.aspect.expect("locked");
    let id = s.active().unwrap();
    let p = s.catalog.photo(id).unwrap();
    let (w, h) = if d.orientation.swaps_axes() { (p.height as f64, p.width as f64) } else { (p.width as f64, p.height as f64) };
    let want = (rect.x1 - rect.x0) * w / ((rect.y1 - rect.y0) * h);
    assert!((aw as f64 / ah as f64 - want).abs() < 0.01, "{aw}:{ah} vs {want}");
    s.execute("crop.aspect", &json!({"aspect": "toggle"})).unwrap();
    assert!(active_dev(&s).crop.aspect.is_none(), "toggle unlocks");
}

// Feature: dragging crop handles (issue 295)
#[test]
fn crop_drag_stops_at_the_image_edge_and_keeps_the_anchor() {
    let mut s = demo();
    s.execute("crop.set", &json!({"rect": [0.2, 0.2, 0.8, 0.8]})).unwrap();
    s.execute("crop.drag", &json!({"handle": "bottomRight", "from": [0.8, 0.8], "to": [1.4, 0.7]})).unwrap();
    let r = active_dev(&s).crop.geometry.rect;
    assert!((r.x0 - 0.2).abs() < 1e-6 && (r.y0 - 0.2).abs() < 1e-6, "anchor moved: {r:?}");
    assert!((r.x1 - 1.0).abs() < 1e-6 && (r.y1 - 0.7).abs() < 1e-6, "{r:?}");
}

#[test]
fn crop_drag_keeps_a_locked_ratio_on_every_handle() {
    let mut s = demo();
    s.execute("crop.aspect", &json!({"aspect": "16x9"})).unwrap();
    let d = active_dev(&s);
    assert!(d.crop.aspect.is_some());
    let want = d.crop.geometry.rect.aspect();
    let r = d.crop.geometry.rect;
    for (handle, to) in [("left", [r.x0 + 0.1, 0.5]), ("top", [0.5, r.y0 + 0.05]), ("bottomRight", [1.3, 1.3]), ("right", [0.9, 0.5])] {
        s.execute("crop.drag", &json!({"handle": handle, "from": [0.5, 0.5], "to": to, "start": [r.x0, r.y0, r.x1, r.y1]})).unwrap();
        let g = active_dev(&s).crop.geometry.rect;
        assert!((g.aspect() - want).abs() < 1e-6, "{handle}: {} vs {want}", g.aspect());
    }
}

// Feature: Shift while dragging keeps the current proportions (issue 614)
#[test]
fn crop_drag_keep_ratio_holds_the_shape_with_the_lock_off() {
    let mut s = demo();
    s.execute("crop.set", &json!({"rect": [0.1, 0.2, 0.7, 0.6]})).unwrap();
    assert!(active_dev(&s).crop.aspect.is_none(), "lock is off");
    let r = active_dev(&s).crop.geometry.rect;
    let want = r.aspect();
    for (handle, to) in [("left", [r.x0 + 0.1, 0.5]), ("top", [0.5, r.y0 + 0.05]), ("bottomRight", [1.3, 1.3]), ("right", [0.9, 0.5])] {
        s.execute("crop.drag", &json!({"handle": handle, "from": [0.5, 0.5], "to": to, "start": [r.x0, r.y0, r.x1, r.y1], "keepRatio": true}))
            .unwrap();
        let g = active_dev(&s).crop.geometry.rect;
        assert!((g.aspect() - want).abs() < 1e-6, "{handle}: {} vs {want}", g.aspect());
        assert!(active_dev(&s).crop.aspect.is_none(), "the lock toggle is untouched");
    }
}

#[test]
fn crop_drag_without_keep_ratio_and_lock_off_is_free() {
    let mut s = demo();
    s.execute("crop.set", &json!({"rect": [0.1, 0.2, 0.7, 0.6]})).unwrap();
    let r = active_dev(&s).crop.geometry.rect;
    let want = r.aspect();
    s.execute("crop.drag", &json!({"handle": "right", "from": [0.7, 0.4], "to": [0.9, 0.4], "start": [r.x0, r.y0, r.x1, r.y1]})).unwrap();
    assert!((active_dev(&s).crop.geometry.rect.aspect() - want).abs() > 1e-3, "ratio changes freely");
    s.execute("crop.drag", &json!({"handle": "right", "from": [0.7, 0.4], "to": [0.9, 0.4], "start": [r.x0, r.y0, r.x1, r.y1], "keepRatio": false}))
        .unwrap();
    assert!((active_dev(&s).crop.geometry.rect.aspect() - want).abs() > 1e-3, "keepRatio false is the same");
}

#[test]
fn crop_drag_rejects_unknown_handles_and_bad_points() {
    let mut s = demo();
    assert!(s.execute("crop.drag", &json!({"handle": "sideways", "from": [0.5, 0.5], "to": [0.6, 0.6]})).is_err());
    assert!(s.execute("crop.drag", &json!({"handle": "move", "from": [0.5], "to": [0.6, 0.6]})).is_err());
    assert!(s.execute("crop.drag", &json!({"handle": "move", "to": [0.6, 0.6]})).is_err());
}

#[test]
fn crop_box_draws_from_the_press_corner() {
    let mut s = demo();
    s.execute("crop.set", &json!({"rect": [0.2, 0.2, 0.8, 0.8]})).unwrap();
    s.execute("crop.box", &json!({"from": [0.1, 0.1], "to": [0.6, 0.7]})).unwrap();
    let r = active_dev(&s).crop.geometry.rect;
    assert!((r.x0 - 0.1).abs() < 1e-9 && (r.y0 - 0.1).abs() < 1e-9, "anchor moved: {r:?}");
    assert!((r.x1 - 0.6).abs() < 1e-9 && (r.y1 - 0.7).abs() < 1e-9, "{r:?}");
    // dragging up-left from its own corner draws the other way
    s.execute("crop.box", &json!({"from": [0.6, 0.7], "to": [0.1, 0.1]})).unwrap();
    let r = active_dev(&s).crop.geometry.rect;
    assert!((r.x1 - 0.6).abs() < 1e-9 && (r.y1 - 0.7).abs() < 1e-9, "anchor moved: {r:?}");
    assert!((r.x0 - 0.1).abs() < 1e-9 && (r.y0 - 0.1).abs() < 1e-9, "{r:?}");
}

#[test]
fn crop_box_stops_at_the_image_edge_and_keeps_the_minimum() {
    let mut s = demo();
    let id = s.active().unwrap();
    let p = s.catalog.photo(id).unwrap();
    let (w, h) = if active_dev(&s).orientation.swaps_axes() { (p.height as f64, p.width as f64) } else { (p.width as f64, p.height as f64) };
    s.execute("crop.box", &json!({"from": [0.9, 0.9], "to": [3.0, 3.0]})).unwrap();
    let r = active_dev(&s).crop.geometry.rect;
    assert!((r.x0 - 0.9).abs() < 1e-9, "anchor moved: {r:?}");
    assert!(r.x1 <= 1.0 + 1e-9 && r.y1 <= 1.0 + 1e-9, "{r:?}");
    assert!(
        r.width() * w >= lightcraft_geom::MIN_CROP_FRACTION * w.min(h) - 1e-6
            && r.height() * h >= lightcraft_geom::MIN_CROP_FRACTION * w.min(h) - 1e-6,
        "{r:?}"
    );
    // a click makes the minimum frame, never an empty one
    s.execute("crop.box", &json!({"from": [0.5, 0.5], "to": [0.5, 0.5]})).unwrap();
    let r = active_dev(&s).crop.geometry.rect;
    assert!(
        (r.width() * w - lightcraft_geom::MIN_CROP_FRACTION * w.min(h)).abs() < 1e-6
            && (r.height() * h - lightcraft_geom::MIN_CROP_FRACTION * w.min(h)).abs() < 1e-6,
        "{r:?}"
    );
}

#[test]
fn crop_box_honours_the_lock_and_shift() {
    let mut s = demo();
    let id = s.active().unwrap();
    let p = s.catalog.photo(id).unwrap();
    let (w, h) = if active_dev(&s).orientation.swaps_axes() { (p.height as f64, p.width as f64) } else { (p.width as f64, p.height as f64) };
    s.execute("crop.aspect", &json!({"aspect": "16x9"})).unwrap();
    // the lock reinterprets the tuple to follow the image's own orientation; the frame is the truth
    let want = active_dev(&s).crop.geometry.rect_px(w, h).aspect();
    s.execute("crop.box", &json!({"from": [0.1, 0.2], "to": [0.6, 0.5]})).unwrap();
    let g = active_dev(&s).crop.geometry;
    assert!((g.rect_px(w, h).aspect() - want).abs() < 1e-6, "{} vs {want}", g.rect_px(w, h).aspect());
    assert!((g.rect.x0 - 0.1).abs() < 1e-9 && (g.rect.y0 - 0.2).abs() < 1e-9, "anchor moved: {:?}", g.rect);
    // Shift holds the drawn shape for one gesture with the lock off
    s.execute("crop.aspect", &json!({"aspect": "toggle"})).unwrap();
    let want = active_dev(&s).crop.geometry.rect_px(w, h).aspect();
    s.execute("crop.box", &json!({"from": [0.1, 0.1], "to": [0.4, 0.4], "keepRatio": true})).unwrap();
    let g = active_dev(&s).crop.geometry;
    assert!((g.rect_px(w, h).aspect() - want).abs() < 1e-6, "{} vs {want}", g.rect_px(w, h).aspect());
    assert!(active_dev(&s).crop.aspect.is_none(), "the lock toggle is untouched");
}

#[test]
fn crop_box_keeps_the_angle_and_stays_inside_when_turned() {
    let mut s = demo();
    s.execute("crop.straighten", &json!({"angle": 30.0})).unwrap();
    s.execute("crop.box", &json!({"from": [0.3, 0.3], "to": [1.5, 1.5]})).unwrap();
    let g = active_dev(&s).crop.geometry;
    assert!((g.angle - 30.0).abs() < 1e-9, "{g:?}");
    let id = s.active().unwrap();
    let p = s.catalog.photo(id).unwrap();
    let (w, h) = if active_dev(&s).orientation.swaps_axes() { (p.height as f64, p.width as f64) } else { (p.width as f64, p.height as f64) };
    assert!(g.is_within_image(w, h), "{g:?}");
    assert!((g.rect.x0 - 0.3).abs() < 1e-9 && (g.rect.y0 - 0.3).abs() < 1e-9, "anchor moved: {:?}", g.rect);
}

#[test]
fn crop_box_rejects_bad_points() {
    let mut s = demo();
    assert!(s.execute("crop.box", &json!({"from": [0.5], "to": [0.6, 0.6]})).is_err());
    assert!(s.execute("crop.box", &json!({"from": [0.5, 0.5]})).is_err());
    assert!(s.execute("crop.box", &json!({"to": [0.6, 0.6]})).is_err());
}

#[test]
fn crop_box_off_the_turned_photo_is_an_error_and_keeps_the_crop() {
    let mut s = demo();
    s.execute("crop.straighten", &json!({"angle": 5.0})).unwrap();
    let before = active_dev(&s).crop;
    assert!(s.execute("crop.box", &json!({"from": [-0.5, -0.5], "to": [0.5, 0.5]})).is_err());
    assert_eq!(before.geometry, active_dev(&s).crop.geometry, "a refused box leaves the crop alone");
}

#[test]
fn crop_aspect_rejects_degenerate_custom_ratios() {
    let mut s = demo();
    let before = active_dev(&s).crop;
    for bad in [json!([0.004, 3]), json!([3, 0]), json!([-1, 2]), json!([1000, 0.01]), json!(["a", 2]), json!([1, 2, 3])] {
        assert!(s.execute("crop.aspect", &json!({"aspect": bad.clone()})).is_err(), "{bad}");
    }
    assert!(s.execute("crop.aspect", &json!({"aspect": "0x5"})).is_err());
    let after = active_dev(&s).crop;
    assert_eq!(before.geometry, after.geometry, "a rejected ratio leaves the crop alone");
    s.execute("crop.aspect", &json!({"aspect": [2.5, 1]})).unwrap();
    assert!(!active_dev(&s).crop.geometry.rect.is_empty());
}

#[test]
fn crop_drag_rejects_non_numeric_points() {
    let mut s = demo();
    assert!(s.execute("crop.drag", &json!({"handle": "move", "from": ["a", 0.5, 0.5], "to": [0.6, 0.6]})).is_err());
    assert!(s.execute("crop.drag", &json!({"handle": "move", "from": [0.5, 0.5], "to": [0.6, 0.6], "start": [0.1, "x", 0.5, 0.5]})).is_err());
}

#[test]
fn paste_from_previous_and_copy_paste_metadata() {
    let mut s = demo();
    let ids: Vec<_> = s.visible().iter().copied().take(3).collect();
    s.execute("library.select", &json!({"ids": [ids[0].0]})).unwrap();
    assert!(s.execute("develop.pastePrevious", &json!({})).is_err(), "nothing before");
    s.execute("develop.set", &json!({"values": {"light.exposure": 0.8}})).unwrap();
    s.execute("photo.setMeta", &json!({"title": "Dawn", "keywords": ["sky", "red"], "creator": "Me"})).unwrap();
    s.execute("photo.copyMetadata", &json!({})).unwrap();
    // move on: the first photo becomes "previous"
    s.execute("library.select", &json!({"ids": [ids[1].0]})).unwrap();
    assert_eq!(s.previous_active, Some(ids[0]));
    let r = s.execute("develop.pastePrevious", &json!({})).unwrap();
    assert_eq!(r["from"].as_u64(), Some(ids[0].0));
    assert_eq!(active_dev(&s).light.exposure, 0.8);
    // metadata: only the chosen fields
    s.execute("photo.pasteMetadata", &json!({"fields": ["title", "keywords"]})).unwrap();
    let m = &s.catalog.photo(ids[1]).unwrap().meta;
    assert_eq!((m.title.as_str(), m.keywords.clone()), ("Dawn", vec!["sky".to_string(), "red".to_string()]));
    assert_ne!(m.creator, "Me");
    s.execute("photo.pasteMetadata", &json!({"ids": [ids[2].0]})).unwrap();
    assert_eq!(s.catalog.photo(ids[2]).unwrap().meta.creator, "Me");
}

#[test]
fn stacks_move_and_split() {
    let mut s = demo();
    let ids: Vec<_> = s.visible().iter().copied().take(5).collect();
    s.execute("library.select", &json!({"ids": ids.iter().map(|i| i.0).collect::<Vec<_>>(), "active": ids[0].0})).unwrap();
    s.execute("stack.group", &json!({"collapsed": false})).unwrap();
    let order = |s: &Session| s.catalog.stack_of(ids[0]).or(s.catalog.stack_of(ids[4])).map(|st| st.photos.clone()).unwrap_or_default();
    let before = order(&s);
    assert_eq!(before.len(), 5);
    s.execute("stack.moveUp", &json!({"id": before[2].0})).unwrap();
    assert_eq!(order(&s)[1], before[2]);
    s.execute("stack.moveDown", &json!({"id": before[2].0})).unwrap();
    assert_eq!(order(&s), before);
    // split at the 4th photo: 3 stay, 2 form a new stack
    s.execute("stack.split", &json!({"id": before[3].0})).unwrap();
    assert_eq!(s.catalog.stack_of(before[0]).unwrap().photos, before[..3].to_vec());
    assert_eq!(s.catalog.stack_of(before[3]).unwrap().photos, before[3..].to_vec());
    // splitting at the last photo of a 2-stack leaves both unstacked
    s.execute("stack.split", &json!({"id": before[4].0})).unwrap();
    assert!(s.catalog.stack_of(before[3]).is_none() && s.catalog.stack_of(before[4]).is_none());
    assert!(s.execute("stack.split", &json!({"id": before[0].0})).is_err(), "the top can't split");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.stack_of(before[3]).unwrap().photos.len(), 2);
}

#[test]
fn filter_presets_save_and_apply() {
    let mut s = demo();
    assert!(s.execute("filter.savePreset", &json!({"name": "Empty"})).is_err(), "nothing to save");
    s.execute("library.filter", &json!({"rating": 4})).unwrap();
    let four = s.visible_cloned().len();
    s.execute("filter.savePreset", &json!({"name": "Best"})).unwrap();
    s.execute("library.clearFilter", &json!({})).unwrap();
    assert!(s.visible_cloned().len() > four);
    let r = s.execute("filter.applyPreset", &json!({"name": "best"})).unwrap();
    assert_eq!(r["photos"].as_u64(), Some(four as u64));
    s.execute("filter.deletePreset", &json!({"name": "Best"})).unwrap();
    assert!(s.filter_presets.is_empty());
}

#[test]
fn auto_bw_mix_separates_colours() {
    let mut s = demo();
    s.execute("develop.autoBwMix", &json!({})).unwrap();
    let d = active_dev(&s);
    assert_eq!(d.treatment, lightcraft_develop::Treatment::Bw);
    let m = d.bw_mix.bands();
    assert!(m.iter().any(|v| *v != 0.0), "some band moved: {m:?}");
    assert!(m.iter().all(|v| v.abs() <= 60.0));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_ne!(active_dev(&s).treatment, lightcraft_develop::Treatment::Bw, "one undo step");
}

#[test]
fn auto_bw_mix_preserves_builtin_creative_profile_at_non_default_amount() {
    let mut s = demo();
    s.execute("develop.autoBwMix", &json!({})).unwrap();
    let plain_mix = active_dev(&s).bw_mix.bands();
    s.execute("edit.undo", &json!({})).unwrap();

    s.execute("develop.profile", &json!({"id": "lc.bw.red-filter", "amount": 150})).unwrap();
    s.execute("develop.autoBwMix", &json!({})).unwrap();
    let with_profile = active_dev(&s);
    assert_eq!(with_profile.profile.id, "lc.bw.red-filter");
    assert_eq!(with_profile.profile.amount, 150.0);
    assert_eq!(with_profile.bw_mix.bands(), plain_mix, "Auto B&W must not subtract built-in creative profile offsets");
}

#[test]
fn auto_sync_carries_only_the_changed_settings() {
    use lightcraft_catalog::PhotoId;
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().take(3).map(|p| p.id.0).collect();
    // the second photo has its own contrast, which must survive
    s.execute("library.select", &json!({"ids": [ids[1]]})).unwrap();
    s.execute("develop.set", &json!({"control": "light.contrast", "value": 25})).unwrap();
    s.execute("library.select", &json!({"ids": ids})).unwrap();
    s.selection.active = Some(PhotoId(ids[0]));
    assert_eq!(s.execute("develop.autoSync", &json!({})).unwrap(), json!({"on": true}));
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.7})).unwrap();
    for id in &ids {
        assert_eq!(s.develop_of(PhotoId(*id)).unwrap().light.exposure, 0.7, "photo {id}");
    }
    assert_eq!(s.develop_of(PhotoId(ids[1])).unwrap().light.contrast, 25.0, "untouched settings stay");
    // a slider drag syncs once, on release
    let shadows: Vec<f64> = ids.iter().map(|id| s.develop_of(PhotoId(*id)).unwrap().light.shadows).collect();
    s.begin_interaction("Shadows").unwrap();
    let mut d = (*s.develop_of(PhotoId(ids[0])).unwrap()).clone();
    d.light.shadows = 40.0;
    s.set_develop(PhotoId(ids[0]), d, "Shadows").unwrap();
    assert_eq!(s.develop_of(PhotoId(ids[2])).unwrap().light.shadows, shadows[2], "not while dragging");
    s.end_interaction().unwrap();
    assert_eq!(s.develop_of(PhotoId(ids[2])).unwrap().light.shadows, 40.0);
    // one undo step reverts every photo
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(ids.iter().map(|id| s.develop_of(PhotoId(*id)).unwrap().light.shadows).collect::<Vec<_>>(), shadows);
    // spot removal belongs to one photo
    let mut d = (*s.develop_of(PhotoId(ids[0])).unwrap()).clone();
    d.spots.push(lightcraft_develop::Spot::default());
    s.set_develop(PhotoId(ids[0]), d, "Remove").unwrap();
    assert!(s.develop_of(PhotoId(ids[1])).unwrap().spots.is_empty());
    // off: only the active photo
    s.execute("develop.autoSync", &json!({"on": false})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": -1})).unwrap();
    assert_eq!(s.develop_of(PhotoId(ids[1])).unwrap().light.exposure, 0.7);
}

#[test]
fn auto_sync_carries_remove_hot_pixels_off() {
    use lightcraft_catalog::PhotoId;
    let mut s = demo();
    let ids: Vec<PhotoId> = s.catalog.photos().take(2).map(|p| p.id).collect();
    for id in &ids {
        let mut d = (*s.develop_of(*id).unwrap()).clone();
        d.detail.nr_outliers = true;
        s.set_develop(*id, d, "Setup").unwrap();
    }
    s.execute("library.select", &json!({"ids": [ids[0].0, ids[1].0], "active": ids[0].0})).unwrap();
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    // off is omitted from the stored JSON: switching it off is still a change Auto Sync carries
    let mut d = (*s.develop_of(ids[0]).unwrap()).clone();
    d.detail.nr_outliers = false;
    s.set_develop(ids[0], d, "Remove Hot Pixels").unwrap();
    assert!(!s.develop_of(ids[1]).unwrap().detail.nr_outliers);
}

/// Lens Blur is not among the default copy groups: a Sync with them leaves the other photo's Lens Blur (its Boost,
/// brushes, shape and area included) as it is, even now that copying states its defaults (issue #5190).
#[test]
fn a_default_sync_leaves_the_other_photos_lens_blur_alone() {
    use lightcraft_catalog::PhotoId;
    use lightcraft_develop::{BrushStroke, FocusArea, FocusShape};
    let mut s = demo();
    let ids: Vec<PhotoId> = s.catalog.photos().take(2).map(|p| p.id).collect();
    let mut d = (*s.develop_of(ids[0]).unwrap()).clone();
    d.lens_blur.enabled = true;
    d.lens_blur.amount = 70.0;
    s.set_develop(ids[0], d, "Setup").unwrap();
    let mut d = (*s.develop_of(ids[1]).unwrap()).clone();
    let b = &mut d.lens_blur;
    b.enabled = true;
    b.amount = 50.0;
    b.boost = 40.0;
    b.transition = 90.0;
    b.focus_mask = Some(1);
    b.focus_strokes = vec![BrushStroke::default()];
    b.blur_strokes = vec![BrushStroke::default()];
    b.shape = FocusShape::Round;
    b.area = Some(FocusArea { center: lightcraft_geom::Point::new(0.6, 0.4), rx: 0.1, ry: 0.1 });
    s.set_develop(ids[1], d, "Setup").unwrap();
    let other = s.develop_of(ids[1]).unwrap().lens_blur.clone();
    s.execute("library.select", &json!({"ids": [ids[0].0, ids[1].0], "active": ids[0].0})).unwrap();
    s.execute("develop.sync", &json!({})).unwrap();
    assert_eq!(s.develop_of(ids[1]).unwrap().lens_blur, other, "a default Sync keeps the other photo's Lens Blur");
}

#[test]
fn auto_sync_carries_a_ring_bokeh_back_to_a_circle() {
    use lightcraft_catalog::PhotoId;
    use lightcraft_develop::Bokeh;
    let mut s = demo();
    let ids: Vec<PhotoId> = s.catalog.photos().take(2).map(|p| p.id).collect();
    for id in &ids {
        let mut d = (*s.develop_of(*id).unwrap()).clone();
        d.lens_blur.bokeh = Bokeh::Ring;
        s.set_develop(*id, d, "Setup").unwrap();
    }
    s.execute("library.select", &json!({"ids": [ids[0].0, ids[1].0], "active": ids[0].0})).unwrap();
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    // a circle is omitted from the stored JSON: going back to it is still a change Auto Sync carries
    let mut d = (*s.develop_of(ids[0]).unwrap()).clone();
    d.lens_blur.bokeh = Bokeh::Circle;
    s.set_develop(ids[0], d, "Bokeh").unwrap();
    assert_eq!(s.develop_of(ids[1]).unwrap().lens_blur.bokeh, Bokeh::Circle);
}

#[test]
fn the_hot_pixel_limit_renders_afresh_only_the_photos_that_remove_hot_pixels() {
    use lightcraft_catalog::PhotoId;
    // The limit is process-wide, and the render keys and denoised pictures of the tests running beside this one
    // depend on it: it is changed in a child process only.
    const CHILD: &str = "LIGHTCRAFT_TEST_HOT_PIXEL_LIMIT_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::the_hot_pixel_limit_renders_afresh_only_the_photos_that_remove_hot_pixels", "--nocapture"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let (out, err) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        assert!(output.status.success(), "{out}\n{err}");
        // (a filter that matches no test, after a rename or a move, succeeds too)
        assert!(out.contains("1 passed"), "the child ran no test:\n{out}\n{err}");
        return;
    }
    let mut s = demo();
    let ids: Vec<PhotoId> = s.catalog.photos().take(2).map(|p| p.id).collect();
    let mut d = (*s.develop_of(ids[0]).unwrap()).clone();
    d.detail.nr_outliers = true;
    s.set_develop(ids[0], d, "Setup").unwrap();
    let keys = |s: &mut crate::Session| ids.iter().map(|id| s.thumb_job(*id, 256).unwrap().cache.unwrap().1).collect::<Vec<_>>();
    let before = keys(&mut s);
    assert_eq!(s.execute("app.hotPixelLimit", &json!({})).unwrap()["default"], 0.2);
    assert!(s.execute("app.hotPixelLimit", &json!({"percent": 0})).is_err());
    assert!(s.execute("app.hotPixelLimit", &json!({"percent": "1"})).is_err());
    let r = s.execute("app.hotPixelLimit", &json!({"percent": 1.5}));
    let after = keys(&mut s);
    s.execute("app.hotPixelLimit", &json!({"percent": 0.2f32})).unwrap();
    assert_eq!(r.unwrap()["percent"], 1.5);
    assert_ne!(after[0], before[0], "a photo that removes hot pixels renders with the new limit");
    assert_eq!(after[1], before[1], "the other photo's thumbnail stays valid");
    assert_eq!(keys(&mut s), before, "the default limit keeps the keys it always had");
}

#[test]
fn auto_sync_camera_local_tone_off_preserves_other_settings() {
    use lightcraft_catalog::PhotoId;
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().take(3).map(|p| p.id.0).collect();
    for (id, (profile, amount, contrast)) in ids.iter().zip([("lc.color", 100, 0), ("lc.vivid", 37, 25), ("lc.mono", 63, -20)]) {
        s.execute("library.select", &json!({"ids": [id]})).unwrap();
        let settings = json!({"profile": {"id": profile, "amount": amount}, "light": {"contrast": contrast}});
        s.execute("develop.merge", &json!({"settings": settings})).unwrap();
    }
    let initial: Vec<_> = ids.iter().map(|id| (*s.develop_of(PhotoId(*id)).unwrap()).clone()).collect();
    assert!(initial.iter().all(|d| !d.profile.camera_local_tone));
    s.execute("library.select", &json!({"ids": [ids[0], ids[1]], "active": ids[0]})).unwrap();
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    let on = json!({"settings": {"profile": {"camera_local_tone": true}}, "label": "Camera Local Tone Mapping"});
    let off = json!({"settings": {"profile": {"camera_local_tone": false}}, "label": "Camera Local Tone Mapping"});

    // Positive control: On reaches both selected photos, changing only this setting.
    s.execute("develop.merge", &on).unwrap();
    let mut synced = initial.clone();
    for d in synced.iter_mut().take(2) {
        d.profile.camera_local_tone = true;
    }
    for (id, expected) in ids.iter().zip(&synced) {
        assert_eq!(s.develop_of(PhotoId(*id)).unwrap().as_ref(), expected, "On: photo {id}");
    }

    let undo_before = s.undo.len();
    let history_before: Vec<_> = ids.iter().map(|id| s.catalog.photo(PhotoId(*id)).unwrap().history.len()).collect();
    s.execute("develop.merge", &off).unwrap();
    assert!(!s.develop_of(PhotoId(ids[0])).unwrap().profile.camera_local_tone);
    assert!(!s.develop_of(PhotoId(ids[1])).unwrap().profile.camera_local_tone, "Auto Sync must carry camera local tone Off");
    assert_eq!(s.undo.len(), undo_before + 1, "Off is one undoable edit");
    for (i, (id, expected)) in ids.iter().zip(&initial).enumerate() {
        let photo = s.catalog.photo(PhotoId(*id)).unwrap();
        assert_eq!(photo.develop.as_ref(), expected, "Off: photo {id}");
        assert_eq!(photo.history.len(), history_before[i] + usize::from(i < 2), "Off history: photo {id}");
        let stored = photo.develop.to_json();
        assert!(stored["profile"].get("camera_local_tone").is_none(), "false stays omitted: photo {id}");
        assert_eq!(&lightcraft_develop::DevelopSettings::from_json(&stored).unwrap(), expected);
    }

    // One Undo/Redo restores the complete settings of both selected photos, not the third.
    s.execute("edit.undo", &json!({})).unwrap();
    for (id, expected) in ids.iter().zip(&synced) {
        assert_eq!(s.develop_of(PhotoId(*id)).unwrap().as_ref(), expected, "Undo: photo {id}");
    }
    s.execute("edit.redo", &json!({})).unwrap();
    for (id, expected) in ids.iter().zip(&initial) {
        assert_eq!(s.develop_of(PhotoId(*id)).unwrap().as_ref(), expected, "Redo: photo {id}");
    }
}

/// Issue #2158 review: the pick's brightness target runs through the calibration the render applies
/// after the mixer, so with a non-identity Calibration the picked spot keeps the rendered luma it
/// actually had — not the luma it would have had without the calibration.
#[test]
fn mixer_neutral_pick_keeps_brightness_through_a_calibration() {
    use crate::media::SourceLevel;

    let mut s = demo();
    let id = s.active().unwrap();
    s.execute("develop.set", &json!({"control": "calibration.redHue", "value": 100.0})).unwrap();
    s.execute("develop.set", &json!({"control": "calibration.redSat", "value": 100.0})).unwrap();
    let d = s.develop_of(id).unwrap_or_default();
    let src = s.source_now(id, SourceLevel::Thumb).unwrap();
    let o = src.oriented(d.orientation);
    let mut pick = None;
    for yi in 2..14 {
        for xi in 2..22 {
            let (x, y) = (xi as f64 / 24.0, yi as f64 / 16.0);
            let c = picked_sample(&o, x, y);
            let lum = 0.2627 * c[0] + 0.678 * c[1] + 0.0593 * c[2];
            let chroma = (c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])) / (c[0].max(c[1]).max(c[2]) + 1e-6);
            if lum > 0.05 && (0.3..0.7).contains(&chroma) {
                pick = Some((x, y));
                break;
            }
        }
        if pick.is_some() {
            break;
        }
    }
    let Some((x, y)) = pick else { panic!("the demo photo has no saturated bright spot") };

    let render_luma = |s: &mut Session| {
        let r = s.render_now(id, o.width, o.height).unwrap();
        let c = rendered_spot(&r.image, x, y);
        let lin = |v: u8| {
            let v = v as f32 / 255.0;
            (if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }) * 255.0
        };
        0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2])
    };
    let before = render_luma(&mut s);

    let r = s.execute("develop.mixerNeutralPick", &json!({"x": x, "y": y})).unwrap();
    assert!(!active_dev(&s).channel_mixer.is_identity(), "the pick set the mixer: {r}");
    let after = render_luma(&mut s);
    assert!((after - before).abs() <= 2.0, "the calibrated brightness is kept: {before} -> {after}");
}

/// Issue #2158 review: with the mixer's own section off the render skipped it, so the brightness the
/// pick keeps is what the spot showed WITHOUT the mixer (diag(2,1,1) brightens a spot by ~26 %) —
/// not what it would have shown through the stored mixer.
#[test]
fn mixer_neutral_pick_with_the_section_off_keeps_the_pre_pick_brightness() {
    use crate::media::SourceLevel;

    let mut s = demo();
    let id = s.active().unwrap();
    // the review's example shape: red doubled
    s.execute("develop.set", &json!({"control": "channelMixer.red.red", "value": 200.0})).unwrap();
    s.execute("develop.sectionEnabled", &json!({"section": "channelMixer", "enabled": false})).unwrap();
    let d = s.develop_of(id).unwrap_or_default();
    let src = s.source_now(id, SourceLevel::Thumb).unwrap();
    let o = src.oriented(d.orientation);
    let mut pick = None;
    for yi in 2..14 {
        for xi in 2..22 {
            let (x, y) = (xi as f64 / 24.0, yi as f64 / 16.0);
            let c = picked_sample(&o, x, y);
            let lum = 0.2627 * c[0] + 0.678 * c[1] + 0.0593 * c[2];
            let chroma = (c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])) / (c[0].max(c[1]).max(c[2]) + 1e-6);
            if lum > 0.05 && (0.1..0.3).contains(&chroma) {
                pick = Some((x, y, c));
                break;
            }
        }
        if pick.is_some() {
            break;
        }
    }
    let Some((x, y, c)) = pick else { panic!("the demo photo has no mildly coloured bright spot") };
    // the spot's red carries enough weight that through the stored mixer it is measurably brighter
    let lum = |c: [f32; 3]| 0.2627 * c[0] + 0.678 * c[1] + 0.0593 * c[2];
    assert!(
        lum([2.0 * c[0], c[1], c[2]]) - lum(c) > 0.04,
        "sanity: through the mixer the spot is brighter: {:?} vs {:?}",
        lum([2.0 * c[0], c[1], c[2]]),
        lum(c)
    );

    let render_luma = |s: &mut Session| {
        let r = s.render_now(id, o.width, o.height).unwrap();
        let c = rendered_spot(&r.image, x, y);
        let lin = |v: u8| {
            let v = v as f32 / 255.0;
            (if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }) * 255.0
        };
        0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2])
    };
    let before = render_luma(&mut s);

    let r = s.execute("develop.mixerNeutralPick", &json!({"x": x, "y": y})).unwrap();
    assert!(active_dev(&s).section_enabled("channelMixer"), "the pick switched the section on: {r}");
    let after = render_luma(&mut s);
    assert!((after - before).abs() <= 2.0, "the pre-pick brightness (without the mixer) is kept: {before} -> {after}");
}

/// Issue #2158 review: with the Color section's eye off the render resets the stored white balance
/// to the defaults (`effective()`), so the pick reads the white balance the same way — neutralizing
/// for the look the photo actually renders, not the stored one the render ignores.
#[test]
fn mixer_neutral_pick_with_color_off_uses_the_white_balance_the_render_shows() {
    use crate::media::SourceLevel;

    let mut s = demo();
    let id = s.active().unwrap();
    // a warm stored white balance the render will ignore (Color's eye off)
    s.execute("develop.wb", &json!({"mode": "custom", "temp": 2000.0, "tint": 20.0})).unwrap();
    s.execute("develop.sectionEnabled", &json!({"section": "color", "enabled": false})).unwrap();
    let d = s.develop_of(id).unwrap_or_default();
    assert_ne!(d.effective().wb.mode, lightcraft_develop::WbMode::Custom, "sanity: effective() drops the stored white balance");

    // a mildly coloured bright spot, as the composing test picks
    let src = s.source_now(id, SourceLevel::Thumb).unwrap();
    let o = src.oriented(d.orientation);
    let mut pick = None;
    for yi in 2..14 {
        for xi in 2..22 {
            let (x, y) = (xi as f64 / 24.0, yi as f64 / 16.0);
            let c = picked_sample(&o, x, y);
            let lum = 0.2627 * c[0] + 0.678 * c[1] + 0.0593 * c[2];
            let chroma = (c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])) / (c[0].max(c[1]).max(c[2]) + 1e-6);
            if lum > 0.05 && (0.1..0.3).contains(&chroma) {
                pick = Some((x, y));
                break;
            }
        }
        if pick.is_some() {
            break;
        }
    }
    let Some((x, y)) = pick else { panic!("the demo photo has no mildly coloured bright spot") };

    s.execute("develop.mixerNeutralPick", &json!({"x": x, "y": y})).unwrap();
    assert!(!active_dev(&s).channel_mixer.is_identity(), "the pick set the mixer");
    assert!(!active_dev(&s).section_enabled("color"), "Color stays off");
    let render = s.render_now(id, o.width, o.height).unwrap();
    let c = rendered_spot(&render.image, x, y);
    assert!(c[0].abs_diff(c[1]).max(c[1].abs_diff(c[2])) <= 3, "the picked spot renders neutral: {c:?}");
}

/// Issue #2158 review: Auto Sync carries the channel mixer both ways — a mix that returns to the
/// identity on the active photo is a change (stored JSON omits the identity, so the delta would
/// otherwise have no mixer key at all), and the other selected photos reset with it.
#[test]
fn auto_sync_resets_the_channel_mixer_when_it_returns_to_identity() {
    use lightcraft_catalog::PhotoId;
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().take(2).map(|p| p.id.0).collect();
    s.execute("library.select", &json!({"ids": [ids[0], ids[1]], "active": ids[0]})).unwrap();
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    // a mix on the active photo reaches the other
    s.execute("develop.set", &json!({"control": "channelMixer.red.red", "value": 0.0})).unwrap();
    s.execute("develop.set", &json!({"control": "channelMixer.red.blue", "value": 100.0})).unwrap();
    assert!(!s.develop_of(PhotoId(ids[1])).unwrap().channel_mixer.is_identity(), "Auto Sync carried the mix out");
    // and back to the identity on the active photo resets the other
    s.execute("develop.set", &json!({"control": "channelMixer.red.red", "value": 100.0})).unwrap();
    s.execute("develop.set", &json!({"control": "channelMixer.red.blue", "value": 0.0})).unwrap();
    assert!(s.develop_of(PhotoId(ids[0])).unwrap().channel_mixer.is_identity());
    assert!(s.develop_of(PhotoId(ids[1])).unwrap().channel_mixer.is_identity(), "Auto Sync resets the mix too");
    // one undo puts the mix back on both
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(!s.develop_of(PhotoId(ids[0])).unwrap().channel_mixer.is_identity());
    assert!(!s.develop_of(PhotoId(ids[1])).unwrap().channel_mixer.is_identity());
}

/// Issue #2158 review: Auto Sync carries the channel mixer whole. The delta between the active
/// photo's settings is leaf-wise, so only the coefficients that changed there used to go over: on a
/// photo whose mixer was already different (here a red/blue swap) the rest stayed, and it ended up
/// with a matrix neither photo had. An edit elsewhere still leaves each photo's own mixer alone.
#[test]
fn auto_sync_carries_the_whole_channel_mixer() {
    use lightcraft_catalog::PhotoId;
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().take(2).map(|p| p.id.0).collect();
    let (a, b) = (PhotoId(ids[0]), PhotoId(ids[1]));
    // the other photo alone gets a red/blue swap
    s.execute("library.select", &json!({"ids": [b.0], "active": b.0})).unwrap();
    s.execute("develop.mixerSwapRB", &json!({})).unwrap();
    let swapped = s.develop_of(b).unwrap().channel_mixer;
    assert!(!swapped.is_identity());
    s.execute("library.select", &json!({"ids": [a.0, b.0], "active": a.0})).unwrap();
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();

    // an edit outside the mixer leaves each photo its own
    s.execute("develop.set", &json!({"control": "light.contrast", "value": 20.0})).unwrap();
    assert_eq!(s.develop_of(b).unwrap().light.contrast, 20.0, "sanity: Auto Sync is carrying edits over");
    assert_eq!(s.develop_of(b).unwrap().channel_mixer, swapped, "an edit elsewhere leaves the other photo's mixer alone");

    // one coefficient changes on the active photo: the other photo gets the active photo's mixer,
    // not its own swap with that one coefficient replaced
    s.execute("develop.set", &json!({"control": "channelMixer.green.green", "value": 80.0})).unwrap();
    let active = s.develop_of(a).unwrap().channel_mixer;
    assert_eq!((active.red.red, active.green.green, active.blue.blue), (100.0, 80.0, 100.0));
    assert_eq!(s.develop_of(b).unwrap().channel_mixer, active, "the other photo has the active photo's mixer");

    // and a swap on the active photo, which changes four coefficients at once, lands the same
    s.execute("develop.mixerSwapRB", &json!({})).unwrap();
    let active = s.develop_of(a).unwrap().channel_mixer;
    assert_eq!(s.develop_of(b).unwrap().channel_mixer, active);
}

/// Auto Sync carries a negative's measurement whole: the delta between two measurements is
/// leaf-wise, and a merge takes a partial one as the whole measurement.
#[test]
fn auto_sync_carries_the_whole_negative_measurement() {
    use lightcraft_catalog::PhotoId;
    use lightcraft_develop::NegativeMeasurement;
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().take(2).map(|p| p.id.0).collect();
    let (a, b) = (PhotoId(ids[0]), PhotoId(ids[1]));
    s.execute("library.select", &json!({"ids": [a.0, b.0], "active": a.0})).unwrap();
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();

    let m1 = NegativeMeasurement { base: [0.6, 0.5, 0.4], black: [0.5; 3], white: [0.1; 3], balance: [1.0; 3] };
    s.execute("develop.merge", &json!({"settings": {"negative": {"enabled": true, "measured": m1}}})).unwrap();
    assert_eq!(s.develop_of(b).unwrap().negative.measured, Some(m1));

    // only the balance changes on the active photo
    let m2 = NegativeMeasurement { balance: [1.2, 1.0, 0.9], ..m1 };
    s.execute("develop.merge", &json!({"settings": {"negative": {"measured": m2}}})).unwrap();
    assert_eq!(s.develop_of(b).unwrap().negative.measured, Some(m2));

    s.execute("develop.merge", &json!({"settings": {"negative": {"measured": null}}})).unwrap();
    assert_eq!(s.develop_of(b).unwrap().negative.measured, None);
}

#[test]
fn auto_sync_camera_local_tone_changes_only_when_edited() {
    use lightcraft_catalog::PhotoId;
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().take(3).map(|p| p.id.0).collect();
    s.execute("library.select", &json!({"ids": [ids[1]]})).unwrap();
    let settings = json!({"profile": {"id": "lc.vivid", "amount": 37, "camera_local_tone": true}, "light": {"contrast": 25}});
    s.execute("develop.merge", &json!({"settings": settings})).unwrap();
    let mut expected: Vec<_> = ids.iter().map(|id| (*s.develop_of(PhotoId(*id)).unwrap()).clone()).collect();
    assert!(!expected[0].profile.camera_local_tone);
    assert!(expected[1].profile.camera_local_tone);
    s.execute("library.select", &json!({"ids": [ids[0], ids[1]], "active": ids[0]})).unwrap();
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();

    // An unrelated edit must not copy the active photo's unchanged false over the peer's true.
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.7})).unwrap();
    for d in expected.iter_mut().take(2) {
        d.light.exposure = 0.7;
    }
    for (id, settings) in ids.iter().zip(&expected) {
        assert_eq!(s.develop_of(PhotoId(*id)).unwrap().as_ref(), settings, "Unrelated edit: photo {id}");
    }

    let peer_history = s.catalog.photo(PhotoId(ids[1])).unwrap().history.len();
    s.execute("develop.merge", &json!({"settings": {"profile": {"camera_local_tone": false}}})).unwrap();
    assert_eq!(s.catalog.photo(PhotoId(ids[1])).unwrap().history.len(), peer_history, "unchanged toggle adds no peer history");
    for (id, settings) in ids.iter().zip(&expected) {
        assert_eq!(s.develop_of(PhotoId(*id)).unwrap().as_ref(), settings, "Unchanged toggle: photo {id}");
    }

    // Direct unchanged edits may still add an active undo step. With Auto Sync off, real
    // Boolean changes affect only the active photo; selected and unselected peers stay exact.
    s.execute("develop.autoSync", &json!({"on": false})).unwrap();
    for on in [true, false] {
        s.execute("develop.merge", &json!({"settings": {"profile": {"camera_local_tone": on}}})).unwrap();
        expected[0].profile.camera_local_tone = on;
        for (id, settings) in ids.iter().zip(&expected) {
            assert_eq!(s.develop_of(PhotoId(*id)).unwrap().as_ref(), settings, "Auto Sync disabled: photo {id}");
        }
    }
}

#[test]
fn auto_sync_hdr_off_returns_selected_photos_to_sdr() {
    use lightcraft_catalog::PhotoId;
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().take(2).map(|p| p.id.0).collect();
    assert_eq!(ids.len(), 2);
    for id in &ids {
        assert_eq!(s.develop_of(PhotoId(*id)).unwrap().hdr, lightcraft_develop::Hdr::default(), "default-HDR fixture");
    }
    s.execute("library.select", &json!({"ids": ids, "active": ids[0]})).unwrap();
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    let enabled = |s: &Session| ids.iter().map(|id| s.develop_of(PhotoId(*id)).unwrap().hdr.enabled).collect::<Vec<_>>();
    s.execute("develop.hdr", &json!({"enabled": true})).unwrap();
    assert_eq!(enabled(&s), vec![true, true], "HDR On must reach both selected photos");
    s.execute("develop.hdr", &json!({"enabled": false})).unwrap();
    assert_eq!(enabled(&s), vec![false, false], "HDR Off must reach both selected photos");
}

#[test]
fn json_delta_keeps_only_changes() {
    let a = json!({"light": {"exposure": 0, "contrast": 5}, "masks": [1], "x": 1});
    let b = json!({"light": {"exposure": 1, "contrast": 5}, "masks": [1, 2], "x": 1});
    assert_eq!(crate::json_delta(&a, &b), Some(json!({"light": {"exposure": 1}, "masks": [1, 2]})));
    assert_eq!(crate::json_delta(&a, &a), None);
}

#[test]
fn build_previews_fills_the_cache() {
    use lightcraft_catalog::PhotoId;
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().take(3).map(|p| p.id.0).collect();
    let cached = |s: &mut Session, id: u64| {
        let t = s.thumb_job(PhotoId(id), 512).unwrap();
        let (c, k) = t.cache.clone().unwrap();
        let q = s.quick_view_job(PhotoId(id), 1024, true).unwrap();
        let (vc, vk) = q.cached[0].clone();
        (c.get(k).is_some(), vc.get(vk).is_some())
    };
    assert_eq!(cached(&mut s, ids[0]), (false, false));
    let r = s.execute("library.buildPreviews", &json!({"ids": [ids[0], ids[1]], "size": "standard", "edge": 512, "wait": true})).unwrap();
    assert_eq!((r["total"].as_u64(), r["done"].as_u64(), r["failed"].as_u64(), r["running"].as_bool()), (Some(2), Some(2), Some(0), Some(false)));
    // view previews are written to the cache in the background
    let t0 = std::time::Instant::now();
    while cached(&mut s, ids[1]) != (true, true) && t0.elapsed().as_secs() < 20 {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(cached(&mut s, ids[0]), (true, true), "thumbnail and loupe view are ready");
    assert_eq!(cached(&mut s, ids[2]), (false, false), "only the photos asked for");
    // background build: returns at once, progress by command
    let r = s.execute("library.buildPreviews", &json!({"ids": [ids[2]], "edge": 512})).unwrap();
    assert_eq!(r["total"], 1);
    let t0 = std::time::Instant::now();
    loop {
        let p = s.execute("library.previewProgress", &json!({})).unwrap();
        if p["running"] == false {
            assert_eq!(p["done"], 1);
            break;
        }
        assert!(t0.elapsed().as_secs() < 60, "build finishes");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(s.execute("library.buildPreviews", &json!({"size": "huge"})).is_err());
}

/// Wait (at most a minute) until no background task is listed.
fn wait_activity_empty(s: &Session) {
    let t0 = std::time::Instant::now();
    while !s.activity.list().is_empty() {
        assert!(t0.elapsed().as_secs() < 60, "tasks still listed: {:?}", s.activity.list());
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Issue #345: a background preview build is a row in the activity stack while it runs.
#[test]
fn preview_build_shows_in_activity_until_it_finishes() {
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().take(4).map(|p| p.id.0).collect();
    let r = s.execute("library.buildPreviews", &json!({"ids": ids, "size": "standard", "edge": 256})).unwrap();
    let tasks = s.activity.list();
    assert_eq!(tasks.first().map(|t| (t.kind, t.total, t.label.as_str())), Some(("previews", 4, "Building previews")), "{tasks:?} {r}");
    assert!(tasks[0].cancellable);
    wait_activity_empty(&s);
    assert_eq!(s.execute("library.previewProgress", &json!({})).unwrap()["running"], false);
}

/// Issue #345: `activity.cancel` stops a preview build like `library.cancelPreviews`. A test-only
/// gate holds the lane at its first photo, so the cancel lands before any render instead of racing
/// a 24 MP one; the accepted cancel must not count that photo.
#[test]
fn activity_cancel_stops_a_preview_build() {
    use crate::cmd::previews::test_gate::{self, PreviewGate, ReleaseOnDrop};
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().take(2).map(|p| p.id.0).collect();
    let gate = PreviewGate::new();
    // also opens the gate if an assertion below panics, so the worker is never stranded
    let release = ReleaseOnDrop(gate.clone());
    test_gate::install(gate.clone());
    s.execute("library.buildPreviews", &json!({"ids": ids, "size": "standard", "edge": 256})).unwrap();
    let id = s.activity.list().first().map(|t| t.id).expect("a previews row");
    assert!(gate.wait_entered(1), "a lane reached its first photo");
    s.execute("activity.cancel", &json!({"id": id})).unwrap();
    let row = s.activity.list().into_iter().find(|t| t.id == id).expect("the row stays while the lane is held");
    assert!(row.cancelling, "the row shows the accepted cancel: {row:?}");
    drop(release);
    wait_activity_empty(&s);
    let p = s.execute("library.previewProgress", &json!({})).unwrap();
    assert_eq!(p["cancelled"], true, "{p}");
    assert_eq!(p["done"], json!(0), "no photo rendered after the accepted cancel: {p}");
    assert_eq!(p["running"], false, "{p}");
}

/// The gated fixture is real work: without a cancel, both photos render and are counted.
#[test]
fn preview_build_at_the_test_gate_completes_without_cancel() {
    use crate::cmd::previews::test_gate::{self, PreviewGate, ReleaseOnDrop};
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().take(2).map(|p| p.id.0).collect();
    let gate = PreviewGate::new();
    let release = ReleaseOnDrop(gate.clone());
    test_gate::install(gate.clone());
    let r = s.execute("library.buildPreviews", &json!({"ids": ids, "size": "standard", "edge": 256})).unwrap();
    assert_eq!(r["total"], json!(2), "{r}");
    assert!(gate.wait_entered(1), "a lane reached its first photo");
    drop(release);
    wait_activity_empty(&s);
    let p = s.execute("library.previewProgress", &json!({})).unwrap();
    assert_eq!(p["running"], false, "{p}");
    assert_eq!(p["cancelled"], false, "{p}");
    assert_eq!(p["done"], json!(2), "both photos rendered: {p}");
    assert_eq!(p["failed"], json!(0), "{p}");
}

/// Colour range: a click samples the colour under it, so the mask selects that colour (white
/// in the mask view) and not a different one; ⇧ adds samples, up to the list's limit.
#[test]
fn color_range_sampling_selects_the_clicked_colour() {
    use lightcraft_pipeline::{MaskView, Overlay};
    let mut s = demo();
    // a flower: magenta petals at the centre, green around them
    let id = s.catalog.photos().find(|p| p.meta.keywords.iter().any(|k| k == "flower")).unwrap().id;
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("mask.add", &json!({"kind": "colorRange"})).unwrap();
    let mask = |s: &mut Session| {
        let m = s.develop_of(id).unwrap().masks[0].clone();
        let job = s.render_job(id, 200, 200, false, true).unwrap().with_overlay(Overlay::Mask {
            id: m.id as u16,
            view: MaskView::WhiteOnBlack,
            color: [255, 0, 0],
            opacity: 100,
        });
        job.run().rendered.unwrap().image
    };
    let at =
        |img: &lightcraft_raster::Rgba8, x: f64, y: f64| img.data[(y * img.height as f64) as usize * img.width + (x * img.width as f64) as usize][0];
    let r = s.execute("mask.sampleColor", &json!({"x": 0.5, "y": 0.5})).unwrap();
    assert_eq!(r["samples"].as_array().unwrap().len(), 1);
    let img = mask(&mut s);
    let (centre, corner) = (at(&img, 0.5, 0.5), at(&img, 0.03, 0.03));
    assert!(centre > 200 && corner < centre / 2, "the sampled colour is selected: centre {centre}, corner {corner}");
    // ⇧-click adds, until the list is full
    let max = lightcraft_develop::MAX_COLOR_RANGE_SAMPLES;
    for _ in 1..max {
        s.execute("mask.sampleColor", &json!({"x": 0.03, "y": 0.03, "add": true})).unwrap();
    }
    let samples = |s: &Session| s.develop_of(id).unwrap().masks[0].components[0].shape.clone();
    let full = samples(&s);
    assert!(matches!(&full, lightcraft_develop::MaskShape::ColorRange { samples, .. } if samples.len() == max));
    assert!(s.execute("mask.sampleColor", &json!({"x": 0.5, "y": 0.52, "add": true})).is_err(), "the list is full");
    assert!(s.execute("mask.sampleColor", &json!({"x": 0.4, "y": 0.4, "x2": 0.6, "y2": 0.6, "add": true})).is_err(), "the list is full");
    assert_eq!(samples(&s), full);
    assert!(at(&mask(&mut s), 0.03, 0.03) > 200, "the added colour is selected too");
    // a plain click starts over
    assert_eq!(s.execute("mask.sampleColor", &json!({"x": 0.5, "y": 0.5})).unwrap()["samples"].as_array().unwrap().len(), 1);
    assert!(s.execute("mask.sampleColor", &json!({"x": 1.5, "y": 0.5})).is_err());
}

#[test]
fn color_range_sampling_selects_the_glowing_colour() {
    use crate::media::SourceLevel;
    use lightcraft_catalog::{Op, Photo, Source};
    use lightcraft_pipeline::{MaskView, Overlay};
    use lightcraft_raster::Rgb32f;
    use std::sync::Arc;

    let mut s = Session::new();
    let id = s.catalog.alloc_photo_id();
    let photo = Photo::new(id, Source::File { path: "gray.png".into() }, "gray.png", "PNG", 48, 48, "");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    s.selection = Selection::single(id);
    s.media.insert(id, SourceLevel::Thumb, Arc::new(Rgb32f::filled(48, 48, [0.25; 3])));

    s.execute("mask.add", &json!({"kind": "colorRange"})).unwrap();
    let mask_id = s.develop_of(id).unwrap().masks[0].id as u16;
    let mask_centre = |s: &mut Session| {
        let job = s.render_job(id, 48, 48, false, true).unwrap().with_overlay(Overlay::Mask {
            id: mask_id,
            view: MaskView::WhiteOnBlack,
            color: [255, 0, 0],
            opacity: 100,
        });
        let image = job.run().rendered.unwrap().image;
        image.data[(image.height / 2) * image.width + image.width / 2][0]
    };
    let point = json!({"x": 0.5, "y": 0.5});
    s.execute("mask.sampleColor", &point).unwrap();
    s.execute("develop.set", &json!({"values": {"effects.glow.amount": 100, "effects.glow.range": 100}})).unwrap();

    let area = json!({"x": 0.4, "y": 0.4, "x2": 0.6, "y2": 0.6});
    for (kind, pick) in [("point", point), ("area", area)] {
        let stale = mask_centre(&mut s);
        assert!(stale < 100, "the pre-Glow sample falls out of range: {stale}");
        s.execute("mask.sampleColor", &pick).unwrap();
        let centre = mask_centre(&mut s);
        assert!(centre > 200, "the {kind} pick selects the centre with Glow active: {centre}");
        s.execute("edit.undo", &json!({})).unwrap();
    }
}

#[test]
fn color_range_sampling_uses_the_lens_blur_guide() {
    use crate::media::SourceLevel;
    use lightcraft_catalog::{Op, Photo, Source};
    use lightcraft_raster::Rgb32f;
    use std::sync::Arc;

    let mut s = Session::new();
    let id = s.catalog.alloc_photo_id();
    let photo = Photo::new(id, Source::File { path: "gray.png".into() }, "gray.png", "PNG", 48, 48, "");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    s.selection = Selection::single(id);
    s.media.insert(id, SourceLevel::Thumb, Arc::new(Rgb32f::filled(48, 48, [0.25; 3])));

    let add_mask = |s: &mut Session| {
        s.execute("mask.add", &json!({"kind": "colorRange"})).unwrap();
        s.active_mask.unwrap()
    };
    let (local, focus, ordinary) = (add_mask(&mut s), add_mask(&mut s), add_mask(&mut s));
    s.execute("mask.adjust", &json!({"id": local, "values": {"lens_blur": 60}})).unwrap();
    s.execute("develop.merge", &json!({"settings": {"lens_blur": {"enabled": true, "amount": 60, "focus_mask": focus}}})).unwrap();

    let pick = |s: &mut Session, id, area| {
        let mut params = json!({"id": id, "x": 0.5, "y": 0.5});
        if area {
            params["x2"] = json!(0.6);
            params["y2"] = json!(0.6);
        }
        s.execute("mask.sampleColor", &params).unwrap()["samples"].clone()
    };
    for id in [local, focus, ordinary] {
        s.execute("develop.set", &json!({"values": {"effects.glow.amount": 0, "effects.glow.range": 100}})).unwrap();
        let before = [pick(&mut s, id, false), pick(&mut s, id, true)];
        assert!(before.iter().all(|samples| samples.as_array().unwrap().len() == 1));

        s.execute("develop.set", &json!({"values": {"effects.glow.amount": 100}})).unwrap();
        let after = [pick(&mut s, id, false), pick(&mut s, id, true)];
        for (before, after) in before.iter().zip(&after) {
            assert_eq!(before == after, id != ordinary, "Glow changes only the ordinary mask's picks");
        }
    }
}

/// Colour range: an area samples the colours under it, replacing the samples or (⇧) adding what
/// they don't cover yet, in one undo step.
#[test]
fn color_range_sampling_an_area() {
    let mut s = demo();
    let id = s.catalog.photos().find(|p| p.meta.keywords.iter().any(|k| k == "flower")).unwrap().id;
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("mask.add", &json!({"kind": "colorRange"})).unwrap();
    let count = |r: &Value| r["samples"].as_array().unwrap().len();
    let r = s.execute("mask.sampleColor", &json!({"x": 0.3, "y": 0.3, "x2": 0.7, "y2": 0.7})).unwrap();
    assert!(count(&r) >= 1 && r["added"] == count(&r), "{r}");
    // (areas of one pixel: the centre, then the differently coloured corner)
    let r = s.execute("mask.sampleColor", &json!({"x": 0.5, "y": 0.5, "x2": 0.5, "y2": 0.5})).unwrap();
    assert_eq!(count(&r), 1, "an area replaces the samples: {r}");
    let centre = r["samples"][0].clone();
    let corner = json!({"x": 0.03, "y": 0.03, "x2": 0.03, "y2": 0.03, "add": true});
    let r = s.execute("mask.sampleColor", &corner).unwrap();
    assert!(count(&r) == 2 && r["added"] == 1 && r["samples"][0] == centre, "{r}");
    let r = s.execute("mask.sampleColor", &corner).unwrap();
    assert!(count(&r) == 2 && r["added"] == 0, "already sampled: {r}");
    // one undo takes back the last area that added something, not the one that didn't
    s.execute("edit.undo", &json!({})).unwrap();
    let d = s.develop_of(id).unwrap();
    assert!(matches!(&d.masks[0].components[0].shape, lightcraft_develop::MaskShape::ColorRange { samples, .. } if samples.len() == 1));
    assert!(s.execute("mask.sampleColor", &json!({"x": 0.3, "y": 0.3, "x2": 0.7})).is_err(), "x2 without y2");
    assert!(s.execute("mask.sampleColor", &json!({"x": 1.2, "y": 0.3, "x2": 1.6, "y2": 0.7})).is_err(), "off the photo");
    // an area that fills the last slots says that colours were left out
    let whole = json!({"x": 0.0, "y": 0.0, "x2": 1.0, "y2": 1.0});
    let r = s.execute("mask.sampleColor", &whole).unwrap();
    assert!(count(&r) >= 3 && r["full"] == false, "room enough: {r}");
    let far: Vec<[f64; 3]> = vec![[0.9, 0.5, 0.5]; lightcraft_develop::MAX_COLOR_RANGE_SAMPLES - 2];
    let shape = json!({"kind": "colorRange", "samples": far, "refine": 50.0});
    s.execute("mask.update", &json!({"shape": shape})).unwrap();
    let mut add = whole.clone();
    add["add"] = json!(true);
    let r = s.execute("mask.sampleColor", &add).unwrap();
    assert!(r["added"] == 2 && r["full"] == true, "the list is full and colours were left out: {r}");
}

#[test]
fn leaving_an_edited_photo_keeps_an_auto_version() {
    use lightcraft_catalog::PhotoId;
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().take(2).map(|p| p.id.0).collect();
    s.execute("library.select", &json!({"ids": [ids[0]]})).unwrap();
    let before = s.catalog.photo(PhotoId(ids[0])).unwrap().versions.len();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.4})).unwrap();
    let undo = s.undo.len();
    s.execute("library.select", &json!({"ids": [ids[1]]})).unwrap();
    let v = s.catalog.photo(PhotoId(ids[0])).unwrap().versions.clone();
    assert_eq!(v.len(), before + 1);
    assert!(v.last().unwrap().auto && v.last().unwrap().settings.light.exposure == 0.4);
    assert_eq!(s.undo.len(), undo, "not an undo step");
    // back and away again without changes: nothing new
    s.execute("library.select", &json!({"ids": [ids[0]]})).unwrap();
    s.execute("library.select", &json!({"ids": [ids[1]]})).unwrap();
    assert_eq!(s.catalog.photo(PhotoId(ids[0])).unwrap().versions.len(), before + 1);
    // at most AUTO_VERSIONS
    for i in 0..(crate::AUTO_VERSIONS + 5) {
        s.execute("library.select", &json!({"ids": [ids[0]]})).unwrap();
        s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.01 * i as f64 + 0.5})).unwrap();
        s.execute("library.select", &json!({"ids": [ids[1]]})).unwrap();
    }
    let autos = s.catalog.photo(PhotoId(ids[0])).unwrap().versions.iter().filter(|v| v.auto).count();
    assert_eq!(autos, crate::AUTO_VERSIONS);
}

#[test]
fn match_total_exposures() {
    use lightcraft_catalog::PhotoId;
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().take(3).map(|p| p.id.0).collect();
    // reference 1/100 f/4 ISO 100, slider +0.5; other 1/50 f/4 ISO 100 (one stop more light)
    for (i, (sh, ap, iso)) in [("1/100", 4.0f32, 100u32), ("1/50", 4.0, 100), ("", 4.0, 100)].iter().enumerate() {
        let mut m = s.catalog.photo(PhotoId(ids[i])).unwrap().meta.clone();
        m.shutter = sh.to_string();
        m.aperture = Some(*ap);
        m.iso = Some(*iso);
        s.commit("t", lightcraft_catalog::Op::SetMeta { id: PhotoId(ids[i]), meta: Box::new(m) }).unwrap();
    }
    s.execute("library.select", &json!({"ids": ids})).unwrap();
    s.selection.active = Some(PhotoId(ids[0]));
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5, "ids": [ids[0]]})).unwrap();
    let r = s.execute("develop.matchExposure", &json!({})).unwrap();
    assert_eq!((r["changed"].as_u64(), r["skipped"].clone()), (Some(1), json!([ids[2]])));
    let e = s.develop_of(PhotoId(ids[1])).unwrap().light.exposure;
    assert!((e - (-0.5)).abs() < 1e-9, "one stop more light → one stop less exposure: {e}");
}

#[test]
fn find_similar_filters_to_look_alikes() {
    let mut s = demo();
    let id = s.catalog.photos().next().unwrap().id;
    let r = s.execute("library.findSimilar", &json!({"id": id.0, "similarity": 0.5})).unwrap();
    let hits: Vec<u64> = r["photos"].as_array().unwrap().iter().map(|h| h["id"].as_u64().unwrap()).collect();
    assert_eq!(hits[0], id.0, "the photo itself is the closest");
    assert!(hits.len() < s.catalog.len(), "not everything looks alike");
    let vis = s.visible_cloned();
    assert!(!vis.is_empty() && vis.iter().all(|v| hits.contains(&v.0)), "the view shows only them");
    s.execute("library.clearFilter", &json!({})).unwrap();
    assert!(s.visible_cloned().len() > vis.len());
}

#[test]
fn find_similar_with_no_hits_shows_no_photos() {
    let mut s = demo();
    let r = s.execute("library.findSimilar", &json!({"similarity": 1.5})).unwrap();
    assert_eq!(r["photos"].as_array().map(Vec::len), Some(0));
    assert_eq!(s.visible_cloned().len(), 0, "an empty Find Similar result must show no photos, not the whole library");
    s.execute("library.clearFilter", &json!({})).unwrap();
    assert_eq!(s.visible_cloned().len(), s.catalog.len(), "Clear Filters brings everything back");
}

#[test]
fn find_similar_of_a_flat_photo_shows_an_empty_view_and_counts_zero() {
    let mut s = demo();
    let photo = s.catalog.photos().next().unwrap().clone();
    // a flat photo's signature is all zeros: it is not similar even to itself
    s.signatures.insert(crate::media::content_key(&photo), [0.0; 64]);
    let r = s.execute("library.findSimilar", &json!({"id": photo.id.0})).unwrap();
    assert_eq!(r["photos"].as_array().map(Vec::len), Some(0));
    assert_eq!(s.visible_cloned().len(), 0, "no matches show nothing, not the whole library");
    assert_eq!(s.catalog.count(&s.filter), 0);
    let chips = crate::filter_chips(&s.filter, &s.catalog);
    assert_eq!(chips.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["Only 0 photos"]);
    s.execute("library.filter", &chips[0].clear).unwrap();
    assert_eq!(s.filter, Default::default(), "the chip clears the empty state");
    assert_eq!(s.visible_cloned().len(), s.catalog.len());
}

/// Issue #3417: "exactly" or "at most" no stars in the filter bar shows the unrated photos, as in
/// Lightroom, instead of switching the rating rule off; "at least" no stars still shows all.
#[test]
fn rating_exactly_or_at_most_zero_shows_the_unrated_photos() {
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().map(|p| p.id.0).collect();
    assert!(ids.len() >= 3);
    s.execute("photo.rate", &json!({"rating": 0, "ids": ids})).unwrap();
    s.execute("photo.rate", &json!({"rating": 2, "ids": [ids[0]]})).unwrap();
    s.execute("photo.rate", &json!({"rating": 5, "ids": [ids[1]]})).unwrap();
    let unrated = ids.len() - 2;
    for op in ["exactly", "atMost"] {
        s.execute("library.filter", &json!({"rating": 0, "ratingOp": op})).unwrap();
        let shown = s.visible_cloned();
        assert_eq!(shown.len(), unrated, "{op} 0");
        assert!(shown.iter().all(|id| s.catalog.photo(*id).unwrap().rating == 0), "{op} 0 shows only unrated photos");
        assert_eq!(s.catalog.count(&s.filter), unrated);
        let chips = crate::filter_chips(&s.filter, &s.catalog);
        assert_eq!(chips.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["Unrated"], "{op}");
        s.execute("library.filter", &chips[0].clear).unwrap();
        assert_eq!(s.filter, Default::default(), "the chip clears the rule and its operator");
        assert_eq!(s.visible_cloned().len(), ids.len());
    }
    s.execute("library.filter", &json!({"rating": 0, "ratingOp": "atLeast"})).unwrap();
    assert_eq!(s.visible_cloned().len(), ids.len(), "at least no stars is every photo");
    assert!(crate::filter_chips(&s.filter, &s.catalog).is_empty());

    // A saved zero-star view must not widen an album that already excludes unrated photos.
    for (name, rating, album_op, bar_op, expected) in [
        ("Rated", 1, "atLeast", "exactly", 0),
        ("Existing high scalar", 7, "exactly", "atMost", 0),
        ("Includes unrated", 3, "atMost", "exactly", unrated),
    ] {
        let r = s.execute("album.createSmart", &json!({"name": name, "rules": {"rating": rating, "ratingOp": album_op}})).unwrap();
        s.execute("library.source", &json!({"kind": "album", "id": r["id"]})).unwrap();
        s.execute("library.filter", &json!({"rating": 0, "ratingOp": bar_op})).unwrap();
        let expected_ids = s.visible_cloned();
        assert_eq!(expected_ids.len(), expected, "{name}: active view");
        let saved = s.execute("album.createSmart", &json!({"name": format!("Saved {name}")})).unwrap();
        assert_eq!(saved["count"], json!(expected), "{name}: save from filter");
        s.execute("library.clearFilter", &json!({})).unwrap();
        s.execute("library.source", &json!({"kind": "album", "id": saved["id"]})).unwrap();
        assert_eq!(s.visible_cloned(), expected_ids, "{name}: reopen saved view");
    }
}

/// The filter bar's Originals / Virtual copies choice shows the photos of one side only, combines with the other rules,
/// and its chip names it and clears it (#5029).
#[test]
fn originals_or_virtual_copies_filter_shows_one_side() {
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().map(|p| p.id.0).collect();
    assert!(ids.len() >= 3);
    let made = s.execute("photo.virtualCopy", &json!({"ids": [ids[0], ids[1]]})).unwrap();
    let copies: Vec<u64> = made["ids"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    assert_eq!(copies.len(), 2);
    let total = s.catalog.len();
    let is_copy = |s: &crate::Session, id: u64| s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().copy_of.is_some();

    s.execute("library.filter", &json!({"virtualCopy": true})).unwrap();
    assert_eq!(s.catalog.count(&s.filter), copies.len(), "only the virtual copies");
    assert!(copies.iter().all(|id| s.filter.matches(s.catalog.photo(lightcraft_catalog::PhotoId(*id)).unwrap(), &s.catalog)));
    assert_eq!(crate::filter_chips(&s.filter, &s.catalog).iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["Virtual copies"]);

    s.execute("library.filter", &json!({"virtualCopy": false})).unwrap();
    assert_eq!(s.catalog.count(&s.filter), total - copies.len(), "only the originals");
    assert!(ids.iter().all(|id| !is_copy(&s, *id)));
    let chips = crate::filter_chips(&s.filter, &s.catalog);
    assert_eq!(chips.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["Originals"]);

    // it narrows together with the other rules: a copy rated 5 and the copies are one photo
    s.execute("photo.rate", &json!({"rating": 5, "ids": [copies[0]]})).unwrap();
    s.execute("library.filter", &json!({"virtualCopy": true, "rating": 5, "ratingOp": "exactly"})).unwrap();
    assert_eq!(s.catalog.count(&s.filter), 1);

    // the chip clears it
    s.execute("library.filter", &json!({"rating": 0, "ratingOp": "atLeast"})).unwrap();
    s.execute("library.filter", &chips[0].clear).unwrap();
    assert_eq!(s.filter, Default::default());
    assert_eq!(s.catalog.count(&s.filter), total);
}

/// The filter bar's No label choice shows the photos without a colour label, alone or as one more choice next to the
/// colours, and its chip names it and clears it (#5028).
#[test]
fn no_label_shows_the_photos_without_a_colour_label() {
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().map(|p| p.id.0).collect();
    assert!(ids.len() >= 3);
    s.execute("photo.label", &json!({"label": null, "ids": ids})).unwrap();
    s.execute("photo.label", &json!({"label": "red", "ids": [ids[0]]})).unwrap();
    s.execute("photo.label", &json!({"label": "blue", "ids": [ids[1]]})).unwrap();
    let unlabeled = ids.len() - 2;
    let label = |s: &crate::Session, id: lightcraft_catalog::PhotoId| s.catalog.photo(id).unwrap().label;

    s.execute("library.filter", &json!({"unlabeled": true})).unwrap();
    let shown = s.visible_cloned();
    assert_eq!(shown.len(), unlabeled);
    assert!(shown.iter().all(|id| label(&s, *id).is_none()), "only the photos without a label");
    assert_eq!(s.catalog.count(&s.filter), unlabeled);
    let chips = crate::filter_chips(&s.filter, &s.catalog);
    assert_eq!(chips.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["Label: No label"]);

    // with a colour, either passes
    s.execute("library.filter", &json!({"labels": ["red"]})).unwrap();
    let shown = s.visible_cloned();
    assert_eq!(shown.len(), unlabeled + 1);
    assert!(shown.contains(&lightcraft_catalog::PhotoId(ids[0])) && !shown.contains(&lightcraft_catalog::PhotoId(ids[1])));
    let chips = crate::filter_chips(&s.filter, &s.catalog);
    assert_eq!(chips[0].label, "Label: Red or No label");

    // the chip clears both
    s.execute("library.filter", &chips[0].clear).unwrap();
    assert_eq!(s.filter, Default::default());
    assert_eq!(s.visible_cloned().len(), ids.len());

    // one colour (`label`) and No label exclude each other: nothing passes, and the chip says why
    s.execute("library.filter", &json!({"label": "red", "unlabeled": true})).unwrap();
    assert!(s.visible_cloned().is_empty());
    assert_eq!(crate::filter_chips(&s.filter, &s.catalog)[0].label, "Label: Red and No label");
}

#[test]
fn find_similar_values_stay_within_zero_and_one() {
    let mut s = demo();
    let id = s.catalog.photos().next().unwrap().id;
    let r = s.execute("library.findSimilar", &json!({"id": id.0, "similarity": -1.0})).unwrap();
    let sims: Vec<f64> = r["photos"].as_array().unwrap().iter().map(|h| h["similarity"].as_f64().unwrap()).collect();
    assert_eq!(sims.len(), s.catalog.len());
    assert!(sims.iter().all(|v| (0.0..=1.0).contains(v)), "{sims:?}");
}

#[test]
fn quick_develop_adds_to_each_photo() {
    use lightcraft_catalog::PhotoId;
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().take(2).map(|p| p.id.0).collect();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5, "ids": [ids[0]]})).unwrap();
    s.execute("library.select", &json!({"ids": ids})).unwrap();
    let before: Vec<f64> = ids.iter().map(|i| s.develop_of(PhotoId(*i)).unwrap().light.exposure).collect();
    s.execute("develop.quickAdjust", &json!({"control": "light.exposure", "delta": 1.0 / 3.0})).unwrap();
    for (i, id) in ids.iter().enumerate() {
        let e = s.develop_of(PhotoId(*id)).unwrap().light.exposure;
        assert!((e - before[i] - 1.0 / 3.0).abs() < 0.02, "{e} vs {}", before[i]);
    }
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.develop_of(PhotoId(ids[0])).unwrap().light.exposure, before[0], "one undo step");
}

#[test]
fn mask_components_invert_duplicate_rename_change_mode_and_delete() {
    use lightcraft_develop::MaskOp;
    let mut s = demo();
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    s.execute("mask.addComponent", &json!({"op": "subtract", "kind": "linear"})).unwrap();
    let mask = |s: &Session| active_dev(s).masks[0].clone();
    let id = mask(&s).id;
    s.execute("mask.component", &json!({"component": 1, "action": "invert"})).unwrap();
    assert!(mask(&s).components[1].invert);
    s.execute("mask.component", &json!({"component": 1, "action": "op", "op": "intersect"})).unwrap();
    assert_eq!(mask(&s).components[1].op, MaskOp::Intersect);
    s.execute("mask.component", &json!({"component": 0, "action": "rename", "name": " Face "})).unwrap();
    assert_eq!(mask(&s).components[0].name.as_deref(), Some("Face"));
    s.execute("mask.component", &json!({"component": 0, "action": "duplicate"})).unwrap();
    assert_eq!(mask(&s).components.len(), 3);
    assert_eq!(mask(&s).components[1].name.as_deref(), Some("Face"));
    // a cleared name falls back to the kind; one undo step each
    s.execute("mask.component", &json!({"component": 1, "action": "rename", "name": ""})).unwrap();
    assert_eq!(mask(&s).components[1].name, None);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(mask(&s).components[1].name.as_deref(), Some("Face"));
    assert!(s.execute("mask.component", &json!({"component": 9, "action": "invert"})).is_err());
    assert!(s.execute("mask.component", &json!({"component": 0, "action": "explode"})).is_err());
    // deleting the last component deletes the mask
    for _ in 0..3 {
        s.execute("mask.component", &json!({"id": id, "component": 0, "action": "delete"})).unwrap();
    }
    assert!(active_dev(&s).masks.is_empty());
    assert_eq!(s.active_mask, None);
}

/// Deleting the last component of another mask (by id) deletes that mask and keeps the selection;
/// deleting the selected mask's last component moves the selection to a mask that is left.
#[test]
fn mask_component_delete_of_another_mask_keeps_the_selection() {
    let mut s = demo();
    let mut ids = Vec::new();
    for _ in 0..3 {
        s.execute("mask.add", &json!({"kind": "linear"})).unwrap();
        ids.push(s.active_mask.unwrap());
    }
    let has = |s: &Session, id: u32| active_dev(s).masks.iter().any(|m| m.id == id);
    s.execute("mask.select", &json!({"id": ids[0]})).unwrap();
    let out = s.execute("mask.component", &json!({"id": ids[1], "component": 0, "action": "delete"})).unwrap();
    assert!(!has(&s, ids[1]));
    assert_eq!(s.active_mask, Some(ids[0]));
    assert_eq!(out["activeMask"], json!(ids[0]));
    s.execute("mask.component", &json!({"component": 0, "action": "delete"})).unwrap();
    assert!(!has(&s, ids[0]));
    assert_eq!(s.active_mask, Some(ids[2]));
}

/// Undoing "add mask" leaves the mask it took away selected; deleting another mask's last component then selects
/// a mask that exists.
#[test]
fn mask_component_delete_replaces_a_selection_that_undo_took_away() {
    let mut s = demo();
    let mut ids = Vec::new();
    for _ in 0..3 {
        s.execute("mask.add", &json!({"kind": "linear"})).unwrap();
        ids.push(s.active_mask.unwrap());
    }
    s.undo_step().unwrap();
    let left = |s: &Session| active_dev(s).masks.iter().map(|m| m.id).collect::<Vec<_>>();
    assert_eq!(left(&s), ids[..2]);
    s.execute("mask.component", &json!({"id": ids[1], "component": 0, "action": "delete"})).unwrap();
    assert_eq!(left(&s), ids[..1]);
    assert_eq!(s.active_mask, Some(ids[0]));
}

#[test]
fn curve_reset_by_channel_and_whole() {
    let mut s = demo();
    let s_curve = [[0.0, 0.0], [0.25, 0.15], [0.75, 0.85], [1.0, 1.0]];
    for ch in ["master", "red", "green", "blue"] {
        s.execute("develop.curve", &json!({"channel": ch, "points": s_curve})).unwrap();
    }
    s.execute("develop.set", &json!({"control": "curve.shadows", "value": 30})).unwrap();
    s.execute("develop.set", &json!({"control": "curve.refineSaturation", "value": 50})).unwrap();
    // one channel
    s.execute("curve.reset", &json!({"channel": "red"})).unwrap();
    let c = active_dev(&s).curve;
    assert!(c.red.is_empty() && c.green.len() == 4 && c.master.len() == 4, "only red resets");
    assert_eq!(c.shadows, 30.0);
    // parametric only
    s.execute("curve.reset", &json!({"channel": "parametric"})).unwrap();
    let c = active_dev(&s).curve;
    assert_eq!(c.shadows, 0.0);
    assert_eq!(c.master.len(), 4, "point curves stay");
    // all point curves, then undo restores them in one step
    s.execute("curve.reset", &json!({"channel": "point"})).unwrap();
    let c = active_dev(&s).curve;
    assert!(c.master.is_empty() && c.green.is_empty() && c.blue.is_empty());
    assert_eq!(c.refine_saturation, 50.0);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(active_dev(&s).curve.master.len(), 4);
    // everything (the default)
    s.execute("curve.reset", &json!({})).unwrap();
    assert_eq!(active_dev(&s).curve, lightcraft_develop::ToneCurve::default());
    assert!(s.execute("curve.reset", &json!({"channel": "alpha"})).is_err());
}

#[test]
fn a_masks_local_curve_through_the_curve_commands() {
    let mut s = demo();
    let s_curve = json!([[0.0, 0.0], [0.25, 0.15], [0.75, 0.85], [1.0, 1.0]]);
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    s.execute("mask.add", &json!({"kind": "linear"})).unwrap();
    let ids: Vec<u32> = active_dev(&s).masks.iter().map(|m| m.id).collect();
    let curve_of = |s: &crate::Session, k: usize| active_dev(s).masks[k].curve.clone();
    // a channel of one mask's curve: the other mask and the photo's Tone Curve stay linear
    s.execute("develop.curve", &json!({"channel": "red", "points": s_curve, "mask": ids[0]})).unwrap();
    s.execute("develop.curve", &json!({"channel": "master", "points": [[0.0, 0.1], [1.0, 1.0]], "mask": ids[0]})).unwrap();
    assert_eq!(curve_of(&s, 0).red.len(), 4);
    assert_eq!(curve_of(&s, 0).master.len(), 2);
    assert!(curve_of(&s, 1).is_empty());
    assert_eq!(active_dev(&s).curve, lightcraft_develop::ToneCurve::default());
    // one undo step per change
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(curve_of(&s, 0).master.is_empty() && curve_of(&s, 0).red.len() == 4);
    // a malformed point refuses the request: the mask's curve and the Tone Curve stay as they were
    let before = active_dev(&s);
    for bad in [json!([[0.5, "x"]]), json!([[0.0, 0.0], [0.5]]), json!([[0.0, 0.0], {"x": 1}]), json!([[0.0, 0.0, 1.0]])] {
        assert!(s.execute("develop.curve", &json!({"channel": "red", "points": bad, "mask": ids[0]})).is_err(), "{bad}");
        assert!(s.execute("develop.curve", &json!({"channel": "red", "points": bad})).is_err(), "{bad}");
    }
    assert_eq!(active_dev(&s), before, "nothing changed");
    // what isn't a mask's curve is refused, nothing changed
    assert!(s.execute("develop.curve", &json!({"channel": "red", "points": s_curve, "mask": 99})).is_err());
    assert!(s.execute("develop.curve", &json!({"channel": "parametric", "points": s_curve, "mask": ids[0]})).is_err());
    assert!(s.execute("develop.curve", &json!({"channel": "red", "points": s_curve, "mask": "first"})).is_err());
    assert!(s.execute("curve.reset", &json!({"channel": "parametric", "mask": ids[0]})).is_err());
    assert_eq!(active_dev(&s), before);
    // presets: applied to, matched on and saved from a mask's curve
    s.execute("curve.applyPreset", &json!({"name": "Strong Contrast", "mask": ids[1]})).unwrap();
    assert_eq!(s.execute("curve.presets", &json!({"mask": ids[1]})).unwrap()["current"], "Strong Contrast");
    assert_eq!(s.execute("curve.presets", &json!({})).unwrap()["current"], "Linear", "the photo's curve is untouched");
    assert!(active_dev(&s).curve.master.is_empty());
    let reply = s.execute("curve.savePreset", &json!({"name": "Red Lift", "mask": ids[0]})).unwrap();
    assert_eq!(reply["current"], "Red Lift", "the mask's curve is the one matched, not the photo's");
    let saved = s.curve_presets.iter().find(|p| p.name == "Red Lift").unwrap().clone();
    assert_eq!((saved.red.len(), saved.master.len()), (4, 0));
    s.execute("curve.applyPreset", &json!({"name": "Red Lift"})).unwrap();
    assert_eq!(active_dev(&s).curve.red.len(), 4, "a mask's curve as a preset for the Tone Curve");
    // points on the diagonal that stop short of a corner are a curve, not Linear: saved and applied as they are
    let inset = json!([[0.25, 0.25], [1.0, 1.0]]);
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    let third = active_dev(&s).masks[2].id;
    s.execute("develop.curve", &json!({"channel": "master", "points": inset, "mask": third})).unwrap();
    assert_ne!(s.execute("curve.presets", &json!({"mask": third})).unwrap()["current"], "Linear");
    s.execute("curve.savePreset", &json!({"name": "Inset", "mask": third})).unwrap();
    s.execute("curve.reset", &json!({"mask": third})).unwrap();
    s.execute("curve.applyPreset", &json!({"name": "Inset", "mask": third})).unwrap();
    assert_eq!(curve_of(&s, 2).master.first().map(|p| (p.x, p.y)), Some((0.25, 0.25)));
    assert_eq!(s.execute("curve.presets", &json!({"mask": third})).unwrap()["current"], "Inset");
    // reset: the RGB curve by each name the Tone Curve's reset takes, another channel, then all of it
    for name in ["master", "rgb", "luma"] {
        s.execute("develop.curve", &json!({"channel": "master", "points": s_curve, "mask": ids[0]})).unwrap();
        assert_eq!(curve_of(&s, 0).master.len(), 4);
        s.execute("curve.reset", &json!({"channel": name, "mask": ids[0]})).unwrap();
        assert!(curve_of(&s, 0).master.is_empty() && curve_of(&s, 0).red.len() == 4, "{name} resets the RGB curve only");
    }
    s.execute("curve.reset", &json!({"channel": "red", "mask": ids[0]})).unwrap();
    assert!(curve_of(&s, 0).is_empty());
    s.execute("curve.reset", &json!({"mask": ids[1]})).unwrap();
    assert!(curve_of(&s, 1).is_empty());
    assert_eq!(active_dev(&s).curve.red.len(), 4, "the Tone Curve stays");
}

#[test]
fn ai_masks_without_the_model_explain_themselves() {
    let mut s = demo();
    let id = s.active().unwrap();
    // an Object mask that could never be computed is refused, not left empty
    let e = s.execute("mask.add", &json!({"kind": "object"})).unwrap_err().to_string();
    assert!(e.contains("SAM 3") || e.contains("not available"), "{e}");
    assert!(!e.contains("invalid parameters"), "shown as is: {e}");
    assert!(s.develop_of(id).unwrap().masks.is_empty());
    // an empty Object component (as an older document may hold) still takes clicks
    let shape = lightcraft_develop::MaskShape::Object { hint: vec![], exclude: vec![], seg: None, detail: vec![], edge: 0.0 };
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.masks.push(lightcraft_develop::Mask {
        id: 1,
        components: vec![lightcraft_develop::MaskComponent { name: None, op: lightcraft_develop::MaskOp::Add, invert: false, shape }],
        ..Default::default()
    });
    s.set_develop(id, d, "test").unwrap();
    s.active_mask = Some(1);
    // clicks and descriptions need the model: an error that says what's missing, nothing changed
    let e = s.execute("mask.objectPoint", &json!({"x": 0.5, "y": 0.5})).unwrap_err().to_string();
    assert!(e.contains("SAM 3") || e.contains("not available"), "{e}");
    let e = s.execute("mask.add", &json!({"kind": "prompt", "text": "sky"})).unwrap_err().to_string();
    assert!(e.contains("SAM 3") || e.contains("not available"), "{e}");
    let empty = std::env::temp_dir().join(format!("lc-no-sam3-{}", std::process::id()));
    s.segmenter.dir = Some(empty.clone());
    let e = s.execute("mask.objectPoint", &json!({"x": 0.5, "y": 0.5})).unwrap_err().to_string();
    assert!(e.contains(&empty.display().to_string()) || e.contains("not available"), "names the folder: {e}");
    assert_eq!(s.develop_of(id).unwrap().masks.len(), 1);
    // bad input is an error, not a crash
    assert!(s.execute("mask.objectPoint", &json!({"x": 1.5, "y": 0.5})).is_err());
    assert!(s.execute("mask.add", &json!({"kind": "prompt", "text": "  "})).is_err());
}

/// A People card's close-up is a square (in pixels) inside the photo, around the face, whatever the
/// face rectangle says: corners, oversized and degenerate rectangles never leave the frame or panic.
#[test]
fn face_job_crops_a_square_inside_the_photo() {
    use lightcraft_geom::Rect;
    let mut s = demo();
    let id = s.active().unwrap();
    let (w, h) = {
        let p = s.catalog.photo(id).unwrap();
        (f64::from(p.width), f64::from(p.height))
    };
    let faces = [
        Rect { x0: 0.40, y0: 0.30, x1: 0.50, y1: 0.45 },
        Rect { x0: 0.0, y0: 0.0, x1: 0.05, y1: 0.05 },
        Rect { x0: 0.95, y0: 0.95, x1: 1.0, y1: 1.0 },
        Rect { x0: -5.0, y0: -5.0, x1: 5.0, y1: 5.0 },
        Rect { x0: 0.5, y0: 0.5, x1: 0.5, y1: 0.5 },
        Rect { x0: f64::NAN, y0: 0.5, x1: 0.6, y1: f64::INFINITY },
    ];
    for face in faces {
        let job = s.face_job(id, face, 256).expect("a job for a photo in the library");
        let r = job.settings.crop.geometry.rect;
        assert!((0.0..=1.0).contains(&r.x0) && (0.0..=1.0).contains(&r.y0) && r.x1 <= 1.0 + 1e-9 && r.y1 <= 1.0 + 1e-9, "{face:?} → {r:?}");
        assert!(r.x1 > r.x0 && r.y1 > r.y0, "{face:?} → {r:?}");
        let (pw, ph) = ((r.x1 - r.x0) * w, (r.y1 - r.y0) * h);
        assert!((pw - ph).abs() < 1e-6 * w.max(h), "square in pixels: {face:?} → {pw} × {ph}");
        assert_eq!(job.settings.crop.geometry.angle, 0.0);
    }
    // a face around (0.45, 0.375) is centred in its crop (room to spare on every side)
    let r = s.face_job(id, faces[0], 256).unwrap().settings.crop.geometry.rect;
    assert!((((r.x0 + r.x1) / 2.0) - 0.45).abs() < 1e-9 && (((r.y0 + r.y1) / 2.0) - 0.375).abs() < 1e-9, "{r:?}");
    assert!(s.face_job(lightcraft_catalog::PhotoId(u64::MAX), faces[0], 256).is_none());
}

/// Regions are on the upright photo; after Rotate Right the close-up still frames the face: the box
/// is carried into the rotated frame the crop lives in, and the crop stays square in rotated pixels.
#[test]
fn face_job_follows_rotate_right() {
    use lightcraft_geom::Rect;
    let mut s = demo();
    let id = s.active().unwrap();
    let (w, h) = {
        let p = s.catalog.photo(id).unwrap();
        (f64::from(p.width), f64::from(p.height))
    };
    // a small face left of centre on the upright photo
    let face = Rect { x0: 0.30, y0: 0.45, x1: 0.35, y1: 0.50 };
    s.execute("photo.rotateRight", &json!({})).unwrap();
    let r = s.face_job(id, face, 256).unwrap().settings.crop.geometry.rect;
    // a quarter turn clockwise puts the left of the photo at the top: centre (0.325, 0.475) → (0.525, 0.325)
    assert!((((r.x0 + r.x1) / 2.0) - 0.525).abs() < 1e-9 && (((r.y0 + r.y1) / 2.0) - 0.325).abs() < 1e-9, "{r:?}");
    // the rotated photo is h × w pixels
    let (pw, ph) = ((r.x1 - r.x0) * h, (r.y1 - r.y0) * w);
    assert!((pw - ph).abs() < 1e-6 * w.max(h), "square in rotated pixels: {pw} × {ph}");
}

/// Rotate Right turns the photo clockwise as it is shown, mirrored or not: the flips come after the
/// turn, so a quarter turn carries a left-to-right mirror over to top-to-bottom. Before, the flag
/// stayed where it was and a photo mirrored once turned the other way.
#[test]
fn rotate_turns_a_mirrored_photo_the_way_it_is_asked() {
    use lightcraft_geom::Orientation;
    let mut s = demo();
    let id = s.active().unwrap();
    let flips = |s: &Session| {
        let d = s.develop_of(id).unwrap();
        (d.orientation, d.crop.flip_h, d.crop.flip_v)
    };
    let start = flips(&s).0;
    s.execute("photo.flipHorizontal", &json!({})).unwrap();
    s.execute("photo.rotateRight", &json!({})).unwrap();
    assert_eq!(flips(&s), (start.rotated(true), false, true));
    // where a point of the stored photo is shown: turned clockwise, then mirrored top to bottom, is
    // the mirrored photo turned clockwise
    let shown = |o: Orientation, (h, v): (bool, bool), (x, y): (f64, f64)| {
        let (x, y) = o.map(x, y, 1.0, 1.0);
        (if h { 1.0 - x } else { x }, if v { 1.0 - y } else { y })
    };
    let p = (0.2, 0.3);
    let mirrored = shown(start, (true, false), p);
    let turned = Orientation::Normal.rotated(true).map(mirrored.0, mirrored.1, 1.0, 1.0);
    let (o, h, v) = flips(&s);
    let now = shown(o, (h, v), p);
    assert!((now.0 - turned.0).abs() < 1e-12 && (now.1 - turned.1).abs() < 1e-12, "{now:?} vs {turned:?}");
    // and back
    s.execute("photo.rotateLeft", &json!({})).unwrap();
    assert_eq!(flips(&s), (start, true, false));
    // both flips are half a turn, which a quarter turn leaves alone
    s.execute("photo.flipVertical", &json!({})).unwrap();
    s.execute("photo.rotateRight", &json!({})).unwrap();
    assert_eq!(flips(&s), (start.rotated(true), true, true));
}

/// Selecting an id that is not in the library is an error, and the selection stays as it was
/// (#182: `select_photos {"ids": [9999]}` answered `selected: 1` and the session lost its photo).
#[test]
fn selecting_an_unknown_photo_is_an_error_and_keeps_the_selection() {
    let mut s = demo();
    let vis = s.visible_cloned();
    s.execute("library.select", &json!({"ids": [vis[0].0]})).unwrap();
    let before = s.selection.clone();
    for p in [
        json!({"ids": [9999]}),
        json!({"ids": [9999], "active": 9999}),
        json!({"ids": [vis[1].0], "active": 9999}),
        json!({"ids": [vis[1].0, 9999]}),
        json!({"ids": [9999], "mode": "add"}),
        json!({"ids": [9999], "mode": "toggle"}),
        json!({"ids": [9999], "mode": "range"}),
    ] {
        let e = s.execute("library.select", &p).unwrap_err().to_string();
        assert!(e.contains("no such photo 9999"), "{p}: {e}");
        assert_eq!(s.selection, before, "{p}");
    }
    assert_eq!(s.active(), Some(vis[0]));
    assert!(s.execute("develop.get", &json!({})).is_ok());
    // queries about an explicit id check it too
    for c in ["develop.get", "photo.inspect", "photo.allMetadata", "history.list"] {
        let e = s.execute(c, &json!({"id": 9999})).unwrap_err().to_string();
        assert!(e.contains("no such photo 9999"), "{c}: {e}");
        assert!(s.execute(c, &json!({"id": vis[1].0})).is_ok(), "{c}");
    }
    // an empty selection is still allowed
    assert_eq!(s.execute("library.select", &json!({"ids": []})).unwrap()["selected"], 0);
}

/// A preset saved by another version may hold keys this one doesn't know: exporting with it keeps
/// working (the stale keys are dropped), while a typo the caller makes is still refused (#181).
#[test]
fn saved_presets_with_unknown_keys_still_export() {
    use crate::export::{ExportOptions, ExportPreset};
    let mut s = demo();
    s.export_presets.push(ExportPreset {
        name: "Old".into(),
        params: json!({"format": "png", "retiredOption": 3, "watermark": {"text": "©", "retiredKey": true}}),
    });
    let p = s.export_params(&json!({"preset": "old", "quality": 80})).unwrap();
    let o = ExportOptions::from_params(&p).unwrap();
    assert_eq!(o.format, crate::export::ExportFormat::Png);
    assert_eq!(o.watermark.map(|w| w.text), Some("©".to_string()));
    assert!(ExportOptions::from_params(&s.export_params(&json!({"preset": "old", "qualty": 80})).unwrap()).is_err());
}

/// Undo and redo bring the photo they change on screen (issue #293): after editing one photo and
/// moving on, Undo makes it the active photo again; a step that changes several photos leaves the
/// selection alone.
#[test]
fn undo_and_redo_show_the_photo_they_change() {
    let mut s = demo();
    let vis = s.visible_cloned();
    let (a, b) = (vis[0], vis[1]);
    s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    s.execute("library.select", &json!({"ids": [b.0]})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.active(), Some(a), "undo shows the photo it changed");
    assert_eq!(s.selection.ids, vec![a]);
    s.execute("library.select", &json!({"ids": [b.0]})).unwrap();
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.active(), Some(a), "so does redo");
    // rating both selected photos is one step over two photos: undoing it leaves the selection
    s.execute("library.select", &json!({"ids": [a.0, b.0], "active": b.0})).unwrap();
    s.execute("photo.rate", &json!({"rating": 3})).unwrap();
    s.execute("library.select", &json!({"ids": [a.0, b.0], "active": a.0})).unwrap();
    let before = s.selection.clone();
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.selection, before, "a step over several photos keeps the selection");
}

#[test]
fn hdr_edits_render_with_their_hdr_histogram() {
    let mut s = demo();
    let id = s.active().unwrap();
    let plain = s.loupe_job(id, 200, 200, true).unwrap().run().rendered.unwrap();
    assert!(plain.histogram.hdr.is_none(), "SDR edits: the image's histogram");
    s.execute("develop.hdr", &json!({"enabled": true, "maxEv": 3})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    let r = s.loupe_job(id, 200, 200, true).unwrap().run().rendered.unwrap();
    let bins = r.histogram.hdr.expect("an HDR edit's histogram");
    assert_eq!(bins.stops, lightcraft_develop::Hdr::MAX_EV_LIMIT as f32, "a fixed scale");
    assert!(r.histogram.above_sdr() > 0.0);
    assert!(r.deep.is_none(), "the preview itself stays the 8-bit SDR rendition");
}

/// Found by fuzzing catalog snapshots: an album filed under one id but naming its own folder's
/// listed itself inside itself, and `albums.list` recursed until the stack overflowed (an abort:
/// no guard catches it). Loading repairs such a catalog (`Catalog::repair`); one that skipped
/// that still lists, the loop cut off.
#[test]
fn albums_list_survives_a_catalog_that_loops() {
    let mut s = Session::with_demo();
    let f = s.execute("album.create", &json!({"name": "F", "folder": true})).unwrap()["id"].as_u64().unwrap();
    let a = s.execute("album.create", &json!({"name": "A", "parent": f})).unwrap()["id"].as_u64().unwrap();
    let mut v: serde_json::Value = serde_json::from_str(&s.catalog.to_snapshot()).unwrap();
    v["albums"][a.to_string()]["id"] = f.into();
    // as read, without the repair a load does
    s.catalog = serde_json::from_value(v).unwrap();
    let r = s.execute("albums.list", &json!({})).unwrap();
    assert!(r.to_string().contains("\"F\""), "{r}");
}

#[test]
fn develop_paste_validates_groups_and_rejects_malformed_with_zero_mutations() {
    let mut s = demo();
    let ids: Vec<_> = s.visible().iter().copied().take(2).collect();
    let photo_a = ids[0];
    let photo_b = ids[1];

    // Photo A has exposure = 1.0, vibrance = 30.0
    s.execute("library.select", &json!({"ids": [photo_a.0]})).unwrap();
    s.execute("develop.set", &json!({"values": {"light.exposure": 1.0, "color.vibrance": 30.0}})).unwrap();
    s.execute("develop.copy", &json!({"groups": ["light", "color"]})).unwrap();

    let initial_b_dev = (*s.develop_of(photo_b).unwrap()).clone();
    let initial_b_hist_len = s.catalog.photo(photo_b).unwrap().history.len();

    // 1. Invalid group names are rejected
    for invalid_group in ["bogusGroup", "LIGHT", "Exposure", "unknown"] {
        let err = s.execute("develop.paste", &json!({"ids": [photo_b.0], "groups": [invalid_group]})).unwrap_err();
        assert!(matches!(err, crate::EngineError::BadParams { .. }));
        assert_eq!(*s.develop_of(photo_b).unwrap(), initial_b_dev);
        assert_eq!(s.catalog.photo(photo_b).unwrap().history.len(), initial_b_hist_len);
    }

    // 2. Incorrect JSON types are rejected
    for invalid_param in [
        json!("light"),           // string instead of sequence
        json!(42),                // number
        json!(true),              // boolean
        json!({"name": "light"}), // object
        json!([123]),             // array of non-string
        json!(["light", 456]),    // mixed array with invalid type
        json!([true]),            // array of bool
    ] {
        let err = s.execute("develop.paste", &json!({"ids": [photo_b.0], "groups": invalid_param})).unwrap_err();
        assert!(matches!(err, crate::EngineError::BadParams { .. }));
        assert_eq!(*s.develop_of(photo_b).unwrap(), initial_b_dev);
        assert_eq!(s.catalog.photo(photo_b).unwrap().history.len(), initial_b_hist_len);
    }

    // 3. Valid groups remain supported: pasting only "light" does not paste "color"
    s.execute("develop.paste", &json!({"ids": [photo_b.0], "groups": ["light"]})).unwrap();
    let dev_after_light = (*s.develop_of(photo_b).unwrap()).clone();
    assert_eq!(dev_after_light.light.exposure, 1.0);
    assert_eq!(dev_after_light.color.vibrance, initial_b_dev.color.vibrance);

    // Reset photo B
    s.execute("library.select", &json!({"ids": [photo_b.0]})).unwrap();
    s.execute("develop.reset", &json!({})).unwrap();
    assert_eq!(s.develop_of(photo_b).unwrap().light.exposure, 0.0);

    // 4. Omitted groups preserves default behavior (all copied groups pasted)
    s.execute("develop.paste", &json!({"ids": [photo_b.0]})).unwrap();
    let dev_after_omitted = (*s.develop_of(photo_b).unwrap()).clone();
    assert_eq!(dev_after_omitted.light.exposure, 1.0);
    assert_eq!(dev_after_omitted.color.vibrance, 30.0);

    // Reset photo B
    s.execute("develop.reset", &json!({})).unwrap();

    // 5. Explicit null behaves as omitted
    s.execute("develop.paste", &json!({"ids": [photo_b.0], "groups": null})).unwrap();
    let dev_after_null = (*s.develop_of(photo_b).unwrap()).clone();
    assert_eq!(dev_after_null.light.exposure, 1.0);
    assert_eq!(dev_after_null.color.vibrance, 30.0);
}

#[test]
fn develop_sync_validates_groups_and_rejects_malformed_with_zero_mutations() {
    let mut s = demo();
    let ids: Vec<_> = s.visible().iter().copied().take(2).collect();
    let photo_a = ids[0];
    let photo_b = ids[1];

    // Setup: Photo A has exposure = 1.0, vibrance = 30.0
    s.execute("library.select", &json!({"ids": [photo_a.0]})).unwrap();
    s.execute("develop.set", &json!({"values": {"light.exposure": 1.0, "color.vibrance": 30.0}})).unwrap();

    // Select Photo A (active) and Photo B
    s.execute("library.select", &json!({"ids": [photo_a.0, photo_b.0], "active": photo_a.0})).unwrap();

    let initial_b_dev = (*s.develop_of(photo_b).unwrap()).clone();
    let initial_b_hist_len = s.catalog.photo(photo_b).unwrap().history.len();

    // 1. Invalid group names are rejected
    for invalid_group in ["bogusGroup", "LIGHT", "WhiteBalance", "invalid_name"] {
        let err = s.execute("develop.sync", &json!({"groups": [invalid_group]})).unwrap_err();
        assert!(matches!(err, crate::EngineError::BadParams { .. }));
        assert_eq!(*s.develop_of(photo_b).unwrap(), initial_b_dev);
        assert_eq!(s.catalog.photo(photo_b).unwrap().history.len(), initial_b_hist_len);
    }

    // 2. Incorrect JSON types are rejected
    for invalid_param in [
        json!("light"),             // string instead of sequence
        json!(100),                 // number
        json!(false),               // boolean
        json!({"groups": "light"}), // object
        json!([999]),               // array of non-string
        json!(["color", false]),    // mixed array with invalid type
        json!([null]),              // array with null
    ] {
        let err = s.execute("develop.sync", &json!({"groups": invalid_param})).unwrap_err();
        assert!(matches!(err, crate::EngineError::BadParams { .. }));
        assert_eq!(*s.develop_of(photo_b).unwrap(), initial_b_dev);
        assert_eq!(s.catalog.photo(photo_b).unwrap().history.len(), initial_b_hist_len);
    }

    // 3. Valid groups remain supported: syncing only "light" does not sync "color"
    s.execute("develop.sync", &json!({"groups": ["light"]})).unwrap();
    let dev_after_light = (*s.develop_of(photo_b).unwrap()).clone();
    assert_eq!(dev_after_light.light.exposure, 1.0);
    assert_eq!(dev_after_light.color.vibrance, initial_b_dev.color.vibrance);

    // Reset photo B
    s.execute("library.select", &json!({"ids": [photo_b.0]})).unwrap();
    s.execute("develop.reset", &json!({})).unwrap();
    assert_eq!(s.develop_of(photo_b).unwrap().light.exposure, 0.0);

    // Reselect Photo A (active) and Photo B
    s.execute("library.select", &json!({"ids": [photo_a.0, photo_b.0], "active": photo_a.0})).unwrap();

    // 4. Omitted groups preserves default behavior (all default copy groups synced)
    s.execute("develop.sync", &json!({})).unwrap();
    let dev_after_omitted = (*s.develop_of(photo_b).unwrap()).clone();
    assert_eq!(dev_after_omitted.light.exposure, 1.0);
    assert_eq!(dev_after_omitted.color.vibrance, 30.0);

    // Reset photo B
    s.execute("library.select", &json!({"ids": [photo_b.0]})).unwrap();
    s.execute("develop.reset", &json!({})).unwrap();

    // Reselect Photo A (active) and Photo B
    s.execute("library.select", &json!({"ids": [photo_a.0, photo_b.0], "active": photo_a.0})).unwrap();

    // 5. Explicit null behaves as omitted
    s.execute("develop.sync", &json!({"groups": null})).unwrap();
    let dev_after_null = (*s.develop_of(photo_b).unwrap()).clone();
    assert_eq!(dev_after_null.light.exposure, 1.0);
    assert_eq!(dev_after_null.color.vibrance, 30.0);
}

#[test]
fn develop_copy_and_paste_previous_validate_groups() {
    let mut s = demo();
    let ids: Vec<_> = s.visible().iter().copied().take(2).collect();
    let photo_a = ids[0];
    let photo_b = ids[1];

    s.execute("library.select", &json!({"ids": [photo_a.0]})).unwrap();
    s.execute("develop.set", &json!({"values": {"light.exposure": 1.5}})).unwrap();

    // develop.copy rejects invalid group
    let copy_err = s.execute("develop.copy", &json!({"groups": ["notAGroup"]})).unwrap_err();
    assert!(matches!(copy_err, crate::EngineError::BadParams { .. }));

    // develop.copy accepts valid groups
    s.execute("develop.copy", &json!({"groups": ["light"]})).unwrap();

    // Switch active photo to photo_b so photo_a becomes previous_active
    s.execute("library.select", &json!({"ids": [photo_b.0]})).unwrap();

    let initial_b_dev = (*s.develop_of(photo_b).unwrap()).clone();

    // develop.pastePrevious rejects invalid group
    let prev_err = s.execute("develop.pastePrevious", &json!({"groups": ["badGroup"]})).unwrap_err();
    assert!(matches!(prev_err, crate::EngineError::BadParams { .. }));
    assert_eq!(*s.develop_of(photo_b).unwrap(), initial_b_dev);

    // develop.pastePrevious accepts valid group
    s.execute("develop.pastePrevious", &json!({"groups": ["light"]})).unwrap();
    assert_eq!(s.develop_of(photo_b).unwrap().light.exposure, 1.5);
}

#[test]
fn presets_validate_groups_on_create_and_update() {
    let mut s = demo();
    s.execute("develop.set", &json!({"values": {"light.exposure": 1.0, "color.vibrance": 25}})).unwrap();
    let initial_preset_count = s.presets.len();

    // 1. preset.create rejects invalid group names and incorrect JSON types without creating a preset
    for invalid_groups in [json!(["bogusGroup"]), json!("light"), json!(123), json!([true]), json!(["light", 99])] {
        let err = s.execute("preset.create", &json!({"name": "Test", "groups": invalid_groups})).unwrap_err();
        assert!(matches!(err, crate::EngineError::BadParams { .. }));
        assert_eq!(s.presets.len(), initial_preset_count);
    }

    // 2. preset.create with valid groups creates a preset with only those groups
    let res = s.execute("preset.create", &json!({"name": "ValidPreset", "groups": ["light"]})).unwrap();
    let pid = res["id"].as_str().unwrap().to_string();
    assert_eq!(s.presets.len(), initial_preset_count + 1);
    let p = s.presets.iter().find(|p| p.id == pid).unwrap();
    assert!(p.settings.get("light").is_some());
    assert!(p.settings.get("color").is_none());

    // 3. preset.create with omitted groups uses default copy groups
    let res_omitted = s.execute("preset.create", &json!({"name": "DefaultPreset"})).unwrap();
    let pid_omitted = res_omitted["id"].as_str().unwrap().to_string();
    let p_omitted = s.presets.iter().find(|p| p.id == pid_omitted).unwrap();
    assert!(p_omitted.settings.get("light").is_some());
    assert!(p_omitted.settings.get("color").is_some());

    // Change develop settings
    s.execute("develop.set", &json!({"values": {"light.exposure": 2.0, "color.vibrance": 50}})).unwrap();

    let preset_before_update = s.presets.iter().find(|p| p.id == pid).unwrap().clone();

    // 4. preset.update rejects invalid group names and incorrect JSON types without modifying the preset
    for invalid_groups in [json!(["bogusGroup"]), json!("color"), json!(999), json!([false]), json!(["color", "bad"])] {
        let err = s.execute("preset.update", &json!({"id": pid, "groups": invalid_groups})).unwrap_err();
        assert!(matches!(err, crate::EngineError::BadParams { .. }));
        let current = s.presets.iter().find(|p| p.id == pid).unwrap();
        assert_eq!(*current, preset_before_update);
    }

    // 5. preset.update with valid groups updates specified groups
    s.execute("preset.update", &json!({"id": pid, "groups": ["light", "color"]})).unwrap();
    let p_after_valid = s.presets.iter().find(|p| p.id == pid).unwrap();
    assert_eq!(p_after_valid.settings["light"]["exposure"], 2.0);
    assert_eq!(p_after_valid.settings["color"]["vibrance"], 50.0);

    // 6. preset.update with omitted groups updates existing preset keys
    s.execute("develop.set", &json!({"values": {"light.exposure": -1.0, "color.vibrance": -20}})).unwrap();
    s.execute("preset.update", &json!({"id": pid})).unwrap();
    let p_after_omitted = s.presets.iter().find(|p| p.id == pid).unwrap();
    assert_eq!(p_after_omitted.settings["light"]["exposure"], -1.0);
    assert_eq!(p_after_omitted.settings["color"]["vibrance"], -20.0);
}

/// A Heal or Remove spot whose size (from a sidecar, which isn't held to the slider's range) is far past the photo
/// made the render's radius infinite: its heal blur and the source it reads went with it, overflowing the blur's box
/// radii and the bilinear sampler (issue #1519). Such spots render, quickly, as a spot over the whole frame.
#[test]
fn oversized_spots_render() {
    use lightcraft_develop::{Spot, SpotMode};
    for size in [10.0, 1e30, f64::MAX, f64::INFINITY, f64::NAN] {
        for mode in [SpotMode::Heal, SpotMode::Remove, SpotMode::Clone] {
            let mut s = demo();
            let id = s.active().unwrap();
            let mut dd = (*s.develop_of(id).unwrap_or_default()).clone();
            dd.spots.push(Spot { mode, points: vec![lightcraft_geom::Point::new(0.5, 0.5)], size, ..Default::default() });
            s.set_develop(id, dd, "Remove").unwrap();
            let t = std::time::Instant::now();
            let r = s.render_now(id, 300, 200).unwrap();
            assert!(r.image.width >= 1 && r.image.height >= 1, "{size} {mode:?}");
            assert!(t.elapsed().as_secs_f64() < 60.0, "{size} {mode:?}: {:?}", t.elapsed());
        }
    }
}

/// Rotate turns the crop with the image: a crop of the left half becomes the top half, and turning back restores it.
#[test]
fn rotate_carries_the_crop_with_the_image() {
    use lightcraft_geom::Rect;
    let mut s = demo();
    let id = s.active().unwrap();
    let mut d = active_dev(&s);
    let left_half = Rect { x0: 0.0, y0: 0.0, x1: 0.5, y1: 1.0 };
    d.crop.geometry.rect = left_half;
    d.crop.aspect = Some((2, 3));
    s.set_develop(id, d, "Crop").unwrap();
    s.execute("photo.rotateRight", &json!({})).unwrap();
    let c = active_dev(&s).crop;
    assert_eq!(c.geometry.rect, Rect { x0: 0.0, y0: 0.0, x1: 1.0, y1: 0.5 });
    assert_eq!(c.aspect, Some((3, 2)), "a locked aspect turns too");
    s.execute("photo.rotateLeft", &json!({})).unwrap();
    let c = active_dev(&s).crop;
    assert_eq!(c.geometry.rect, left_half);
    assert_eq!(c.aspect, Some((2, 3)));
}

/// A call that names its photos with a malformed `id` or `ids` (a string, a mixed list) is refused and changes
/// nothing; it used to act on the selection, or on the valid part of the list (issue #1506). Leaving the targets
/// out still means the selection.
#[test]
fn malformed_photo_targets_are_refused_not_widened() {
    use lightcraft_catalog::PhotoId;
    let mut s = Session::with_demo();
    let ids: Vec<u64> = s.catalog.photos().take(3).map(|p| p.id.0).collect();
    s.execute("library.select", &json!({"ids": [ids[0], ids[1]]})).unwrap();
    let rating = |s: &Session, i: u64| s.catalog.photo(PhotoId(i)).unwrap().rating;
    let before: Vec<u8> = ids.iter().map(|i| rating(&s, *i)).collect();
    for bad in [
        json!({"rating": 5, "id": "5"}),
        json!({"rating": 5, "ids": [ids[2], "x"]}),
        json!({"rating": 5, "ids": ids[2].to_string()}),
        json!({"rating": 5, "id": -1}),
    ] {
        let err = s.execute("photo.rate", &bad).unwrap_err();
        assert!(matches!(&err, crate::EngineError::BadParams { cmd, .. } if cmd == "photo.rate"), "{bad}: {err}");
        assert_eq!(ids.iter().map(|i| rating(&s, *i)).collect::<Vec<_>>(), before, "{bad} changed a rating");
    }
    let snapshot = s.catalog.to_snapshot();
    assert!(s.execute("photo.deletePermanently", &json!({"id": "5"})).is_err());
    assert_eq!(s.catalog.to_snapshot(), snapshot, "nothing deleted");
    // no targets, or a null one: the selection
    s.execute("photo.rate", &json!({"rating": 4, "id": null})).unwrap();
    assert_eq!((rating(&s, ids[0]), rating(&s, ids[1]), rating(&s, ids[2])), (4, 4, before[2]));
    // a preset's id is not a photo target
    let preset = s.presets.first().unwrap().id.clone();
    s.execute("preset.apply", &json!({"id": preset})).unwrap();
}

/// Sync Settings and Copy / Paste with the Light group from a photo without HDR switch HDR off on the target, as
/// Auto Sync does. A group that doesn't hold HDR leaves it on.
#[test]
fn sync_and_paste_from_a_photo_without_hdr_switch_hdr_off() {
    let mut s = demo();
    let ids: Vec<_> = s.visible().iter().copied().take(2).collect();
    let (a, b) = (ids[0], ids[1]);
    let plain = s.develop_of(a).unwrap().hdr;
    assert!(plain.is_default(), "default-HDR fixture");
    let hdr_on = |s: &mut Session| {
        s.execute("library.select", &json!({"ids": [b.0]})).unwrap();
        s.execute("develop.hdr", &json!({"enabled": true})).unwrap();
        s.execute("library.select", &json!({"ids": [a.0, b.0], "active": a.0})).unwrap();
        assert!(s.develop_of(b).unwrap().hdr.enabled);
    };
    hdr_on(&mut s);
    s.execute("develop.sync", &json!({"groups": ["color"]})).unwrap();
    assert!(s.develop_of(b).unwrap().hdr.enabled, "Color doesn't hold HDR");
    s.execute("develop.sync", &json!({})).unwrap();
    assert_eq!(s.develop_of(b).unwrap().hdr, plain, "Sync Settings");

    hdr_on(&mut s);
    s.execute("develop.copy", &json!({"groups": ["light"]})).unwrap();
    s.execute("develop.paste", &json!({"ids": [b.0]})).unwrap();
    assert_eq!(s.develop_of(b).unwrap().hdr, plain, "Copy and Paste");
}

#[test]
fn auto_sync_hdr_enabled_preserves_per_photo_tuning() {
    use lightcraft_develop::{DevelopSettings, Hdr, ProcessVersion};
    let mut s = demo();
    let ids: Vec<_> = s.catalog.photos().take(2).map(|p| p.id).collect();
    assert_eq!(ids.len(), 2);
    s.execute("develop.autoSync", &json!({"on": false})).unwrap();
    // Keep distinct stored processes explicit: the default is now V2; no rendering claim is made.
    let mut expected = [DevelopSettings::default(), DevelopSettings { process: ProcessVersion(2), ..DevelopSettings::default() }];
    expected[0].process = ProcessVersion(1);
    expected[0].light.exposure = 0.5;
    expected[0].light.contrast = 12.0;
    expected[1].light.exposure = -0.25;
    expected[1].light.contrast = -22.0;
    expected[1].hdr = Hdr {
        enabled: false,
        max_ev: 4.0,
        sdr_brightness: 11.0,
        sdr_contrast: -12.0,
        sdr_highlights: 13.0,
        sdr_shadows: -14.0,
        sdr_whites: 15.0,
        sdr_clarity: -16.0,
    };
    for (id, settings) in ids.iter().zip(&expected) {
        s.set_develop(*id, settings.clone(), "HDR tuning fixture").unwrap();
    }
    s.execute("library.select", &json!({"ids": ids.iter().map(|id| id.0).collect::<Vec<_>>(), "active": ids[0].0})).unwrap();
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    let selection = s.selection.clone();
    for enabled in [true, false] {
        s.execute("develop.hdr", &json!({"enabled": enabled})).unwrap();
        for (id, settings) in ids.iter().zip(&mut expected) {
            settings.hdr.enabled = enabled;
            let actual = s.develop_of(*id).unwrap();
            assert_eq!(actual.hdr, settings.hdr, "HDR tuning must survive enabled={enabled} for photo {id:?}");
            assert_eq!(actual.as_ref(), &*settings, "other per-photo edits and process must survive enabled={enabled}");
        }
        assert_eq!(s.selection, selection, "selection and active photo must survive enabled={enabled}");
        assert!(s.auto_sync, "Auto Sync must remain enabled");
    }
}

/// Interaction snapshots own the complete before-image used by cancel and committed inverses.
/// These use real engine commands and catalog records, without a UI timestamp repair.
mod interaction_edit_metadata {
    use super::{Session, demo, json};
    use lightcraft_catalog::{Op, PhotoId};
    use serde_json::Value;

    const PRIOR: &str = "2001-02-03T04:05:06";
    const CURRENT: &str = "2026-11-21T06:00:00";

    fn records(s: &Session, ids: [PhotoId; 2]) -> [Value; 2] {
        ids.map(|id| serde_json::to_value(s.catalog.photo(id).unwrap()).unwrap())
    }

    fn fixture(prior: Option<&str>) -> (Session, [PhotoId; 2]) {
        let mut s = demo();
        let visible = s.visible_cloned();
        let ids = [visible[0], visible[1]];
        s.execute("library.select", &json!({"ids":[ids[0].0,ids[1].0],"active":ids[0].0})).unwrap();
        s.execute("develop.autoSync", &json!({"on":false})).unwrap();
        s.clock = Box::new(|| CURRENT.to_owned());
        // Initial catalog data, not a production workaround: Some and None are independent inputs.
        let settings = s.develop_of(ids[0]).unwrap();
        s.catalog.apply(Op::SetDevelop { id: ids[0], settings, label: "Fixture timestamp".into(), edited: prior.map(str::to_owned) }).unwrap();
        (s, ids)
    }

    fn set(s: &mut Session, value: f64) {
        s.execute("develop.set", &json!({"control":"light.exposure","value":value})).unwrap();
    }

    fn release_undo_redo(prior: Option<&str>) {
        let (mut s, ids) = fixture(prior);
        let before = records(&s, ids);
        let original = s.develop_of(ids[0]).unwrap().light.exposure;
        let undo = s.undo.len();
        s.execute("develop.beginInteraction", &json!({"label":"Exposure"})).unwrap();
        assert_eq!(records(&s, ids), before, "Begin preserves the exact prior optional timestamp and both complete photos");
        set(&mut s, original + 0.25);
        assert_eq!(s.catalog.photo(ids[0]).unwrap().edited.as_deref(), Some(CURRENT));
        assert_eq!(s.undo.len(), undo, "first live update is not an Undo entry");
        assert_eq!(records(&s, ids)[1], before[1], "first live update never edits the neighbor");
        set(&mut s, original + 0.5);
        assert_eq!(s.undo.len(), undo, "later live updates remain one interaction");
        s.execute("develop.endInteraction", &json!({})).unwrap();
        let committed = records(&s, ids);
        assert_eq!(s.develop_of(ids[0]).unwrap().light.exposure, original + 0.5);
        assert_eq!(s.catalog.photo(ids[0]).unwrap().edited.as_deref(), Some(CURRENT));
        assert_eq!(committed[1], before[1], "release never edits the complete neighbor");
        assert_eq!(s.undo.len(), undo + 1, "release commits exactly one Undo entry");
        assert!(s.interaction.is_none());
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(records(&s, ids), before, "Undo restores the complete original photos, exact optional timestamp, value and history");
        assert_eq!(s.undo.len(), undo);
        s.execute("edit.redo", &json!({})).unwrap();
        assert_eq!(records(&s, ids), committed, "Redo restores the complete committed photos and committed timestamp/value pair");
        assert_eq!(s.undo.len(), undo + 1);
    }

    fn cancel(prior: Option<&str>) {
        let (mut s, ids) = fixture(prior);
        let before = records(&s, ids);
        let original = s.develop_of(ids[0]).unwrap().light.exposure;
        let (undo, redo) = (s.undo.len(), s.redo.len());
        s.execute("develop.beginInteraction", &json!({"label":"Exposure"})).unwrap();
        assert_eq!(records(&s, ids), before);
        set(&mut s, original + 0.75);
        assert_eq!(s.catalog.photo(ids[0]).unwrap().edited.as_deref(), Some(CURRENT));
        assert_eq!(records(&s, ids)[1], before[1]);
        s.execute("develop.cancelInteraction", &json!({})).unwrap();
        assert_eq!(records(&s, ids), before, "Cancel restores the entire prior target and optional timestamp, leaving its neighbor unchanged");
        assert_eq!((s.undo.len(), s.redo.len()), (undo, redo), "Cancel adds neither Undo nor Redo entries");
        assert!(s.interaction.is_none());
    }

    fn return_to_original(prior: Option<&str>) {
        let (mut s, ids) = fixture(prior);
        let before = records(&s, ids);
        let original = s.develop_of(ids[0]).unwrap().light.exposure;
        let (undo, redo) = (s.undo.len(), s.redo.len());
        let revision = s.catalog.revision;
        s.execute("develop.beginInteraction", &json!({"label":"Exposure"})).unwrap();
        s.execute("develop.endInteraction", &json!({})).unwrap();
        assert_eq!(s.catalog.revision, revision, "an untouched Begin/End does not manufacture a catalog mutation");
        assert_eq!(records(&s, ids), before);
        s.execute("develop.beginInteraction", &json!({"label":"Exposure"})).unwrap();
        set(&mut s, original + 0.5);
        set(&mut s, original);
        assert_eq!(s.catalog.photo(ids[0]).unwrap().edited.as_deref(), Some(CURRENT), "the preview still carries the new timestamp before release");
        s.execute("develop.endInteraction", &json!({})).unwrap();
        assert_eq!(records(&s, ids), before, "return-to-start is a complete no-op, including the optional timestamp and neighbor");
        assert_eq!((s.undo.len(), s.redo.len()), (undo, redo));
        assert!(s.interaction.is_none());
    }

    fn attachment(prior: Option<&str>) {
        let (mut s, ids) = fixture(prior);
        s.execute("mask.add", &json!({"kind":"linear"})).unwrap();
        let mut old = (*s.develop_of(ids[0]).unwrap()).clone();
        old.masks[0].on_photo = false;
        s.catalog
            .apply(Op::SetDevelop {
                id: ids[0],
                settings: std::sync::Arc::new(old.clone()),
                label: "Legacy fixture".into(),
                edited: prior.map(str::to_owned),
            })
            .unwrap();
        let before = records(&s, ids);
        let mut attached = old.clone();
        s.attach_masks(ids[0], &old, &mut attached);
        assert!(attached.masks.iter().all(|mask| mask.on_photo), "fixture actually exercises legacy attachment");
        let mut canonical = before.clone();
        canonical[0]["develop"] = serde_json::to_value(&attached).unwrap();
        let undo = s.undo.len();
        s.execute("develop.beginInteraction", &json!({"label":"Exposure"})).unwrap();
        assert_eq!(records(&s, ids), canonical, "Begin performs only existing attachment, retaining the exact optional timestamp and neighbor");
        assert_eq!(&*s.interaction.as_ref().unwrap().original, &attached, "the interaction still snapshots canonical on-photo settings");
        set(&mut s, attached.light.exposure + 0.25);
        s.execute("develop.cancelInteraction", &json!({})).unwrap();
        assert_eq!(records(&s, ids), canonical, "Cancel keeps existing attachment semantics while restoring the original timestamp");
        assert_eq!(s.undo.len(), undo);
    }

    /// An edit committed while a drag is open (Reset Edits, say) is newer than the drag's snapshot,
    /// and the drag keeps previewing on top of it: cancelling gives that preview up and comes back
    /// to what the edit left, not to the settings from before the drag (CodeRabbit #4750).
    #[test]
    fn cancel_after_a_committed_edit_drops_a_later_preview() {
        let (mut s, ids) = fixture(None);
        // a committed edit the drag starts from, so the reset below is a third, distinct state
        set(&mut s, 1.75);
        let before = records(&s, ids);
        let (undo, redo) = (s.undo.len(), s.redo.len());
        s.execute("develop.beginInteraction", &json!({"label":"Exposure"})).unwrap();
        set(&mut s, 0.25);
        assert_eq!(s.undo.len(), undo, "live updates are not Undo entries");
        s.execute("develop.reset", &json!({})).unwrap();
        let reset = records(&s, ids);
        assert_ne!(reset[0]["develop"], before[0]["develop"], "the committed edit actually replaced the settings");
        assert_eq!(s.undo.len(), undo + 1, "Reset is one committed step");
        // the drag goes on: its preview is not the photo's state, and no command saw it
        set(&mut s, 0.5);
        assert_ne!(records(&s, ids)[0]["develop"], reset[0]["develop"], "the drag previewed on top of the reset");
        assert_eq!(s.undo.len(), undo + 1, "a live preview adds no step");
        s.execute("develop.cancelInteraction", &json!({})).unwrap();
        assert_eq!(records(&s, ids), reset, "Cancel drops the later preview and keeps what the committed edit left");
        assert_eq!((s.undo.len(), s.redo.len()), (undo + 1, redo), "Cancel adds neither Undo nor Redo entries");
        assert!(s.interaction.is_none());
    }

    /// Releasing a drag that an edit was committed during commits the drag's own change as a step
    /// from that edit, so Undo goes back to it rather than over it (CodeRabbit #4750).
    #[test]
    fn release_after_a_committed_edit_steps_back_to_it() {
        let (mut s, ids) = fixture(None);
        set(&mut s, 1.75);
        let undo = s.undo.len();
        s.execute("develop.beginInteraction", &json!({"label":"Exposure"})).unwrap();
        set(&mut s, 0.25);
        s.execute("develop.reset", &json!({})).unwrap();
        let reset = records(&s, ids);
        let reset_develop = (*s.develop_of(ids[0]).unwrap()).clone();
        set(&mut s, 0.5);
        let preview = (*s.develop_of(ids[0]).unwrap()).clone();
        assert_ne!(preview, reset_develop, "the drag previewed on top of the reset");
        s.execute("develop.endInteraction", &json!({})).unwrap();
        assert_eq!(*s.develop_of(ids[0]).unwrap(), preview, "release keeps the drag's own change");
        assert_eq!(s.undo.len(), undo + 2, "the committed edit and the drag are two steps");
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(records(&s, ids), reset, "Undo goes back to what the committed edit left, not before the drag");
        assert!(s.interaction.is_none());
    }

    #[test]
    fn release_undo_redo_restore_prior_some_timestamp_and_complete_photos() {
        release_undo_redo(Some(PRIOR));
    }
    #[test]
    fn release_undo_redo_restore_prior_none_timestamp_and_complete_photos() {
        release_undo_redo(None);
    }
    #[test]
    fn cancel_restores_prior_some_timestamp_and_untouched_neighbor() {
        cancel(Some(PRIOR));
    }
    #[test]
    fn cancel_restores_prior_none_timestamp_and_untouched_neighbor() {
        cancel(None);
    }
    #[test]
    fn no_op_release_preserves_prior_some_timestamp_without_history() {
        return_to_original(Some(PRIOR));
    }
    #[test]
    fn no_op_release_preserves_prior_none_timestamp_without_history() {
        return_to_original(None);
    }
    #[test]
    fn legacy_attachment_preserves_prior_some_timestamp_before_snapshot() {
        attachment(Some(PRIOR));
    }
    #[test]
    fn legacy_attachment_preserves_prior_none_timestamp_before_snapshot() {
        attachment(None);
    }
}

/// Upright that finds nothing to correct says why instead of silently doing nothing.
#[test]
fn upright_says_why_it_found_nothing_to_correct() {
    let mut s = demo();
    let mut noted = 0;
    for id in s.visible().iter().copied().take(4).collect::<Vec<_>>() {
        s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
        let r = s.execute("geometry.upright", &json!({"mode": "vertical"})).unwrap();
        let identity = r["transform"] == serde_json::to_value(lightcraft_geom::Homography::IDENTITY).unwrap();
        match r["note"].as_str() {
            Some(note) => {
                noted += 1;
                assert!(identity || note.contains(" instead."), "a correction was applied but the note doesn't say which: {r}");
                assert!(note.starts_with("No vertical correction: "), "{note}");
            }
            None => assert!(!identity, "a vertical correction was found: {r}"),
        }
    }
    assert!(noted > 0, "the demo's natural scenes have no verticals to correct");
    let r = s.execute("geometry.upright", &json!({"mode": "off"})).unwrap();
    assert!(r["note"].is_null());
}

/// A reset of what is already at its default, and a section switched to how it already is, record nothing: an empty
/// step would make Undo seem to do nothing, and would clear Redo.
#[test]
fn resets_and_switches_that_change_nothing_add_no_undo_step() {
    let mut s = demo();
    let id = s.active().unwrap();
    s.execute("develop.set", &json!({"values": {"effects.clarity": 20.0}})).unwrap();
    s.execute("develop.set", &json!({"values": {"light.exposure": 1.0}})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    let (undo, redo) = (s.undo.len(), s.redo.len());
    assert_eq!(redo, 1);
    let history = s.catalog.photo(id).unwrap().history.len();
    for (c, p) in [
        ("develop.resetControl", json!({"control": "light.exposure"})),
        ("develop.resetSection", json!({"section": "light"})),
        ("develop.sectionEnabled", json!({"section": "effects", "enabled": true})),
    ] {
        s.execute(c, &p).unwrap();
        assert_eq!((s.undo.len(), s.redo.len()), (undo, redo), "{c}");
        assert_eq!(s.catalog.photo(id).unwrap().history.len(), history, "{c}");
    }
    // one that does change the photo is still a step
    s.execute("develop.resetControl", &json!({"control": "effects.clarity"})).unwrap();
    s.execute("develop.sectionEnabled", &json!({"section": "effects", "enabled": false})).unwrap();
    assert_eq!(s.undo.len(), undo + 2);
}
