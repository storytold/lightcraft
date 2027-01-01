//! Deleting a stacked RAW+JPEG pair, and the JPEGs of pairs, asks first when the setting says so.

use std::time::Duration;

use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
use serde_json::json;

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

/// The folder of a test's two files, gone with it.
struct Shoot(std::path::PathBuf);

impl Drop for Shoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Two demo photos as a raw and its JPEG, the raw selected. Their files are there (`tag` names their folder).
fn with_pair(tag: &str) -> (Headless, PhotoId, PhotoId, Shoot) {
    let dir = Shoot(std::env::temp_dir().join(format!("lc-ui-rawjpeg-{tag}-{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let mut s = lightcraft_engine::Session::with_demo();
    let ids: Vec<PhotoId> = s.visible_cloned().into_iter().take(2).collect();
    for (id, name, kind) in [(ids[0], "DSC_1.NEF", MediaKind::Raw), (ids[1], "DSC_1.JPG", MediaKind::Image)] {
        let mut p = Photo::clone(s.catalog.photo(id).unwrap());
        p.kind = kind;
        p.file_name = name.into();
        p.captured = Some("2026-05-01T10:00:00".into());
        let path = dir.0.join(name);
        let bytes = if kind == MediaKind::Raw { super::dng_redo::bayer_raw() } else { b"x".to_vec() };
        std::fs::write(&path, &bytes).unwrap();
        (p.file_size, p.content_hash) = (bytes.len() as u64, Some(lightcraft_preview::hash_bytes(&bytes).to_string()));
        p.source = Source::File { path: path.to_string_lossy().to_string() };
        s.catalog.apply(Op::RemovePhoto { id }).unwrap();
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let mut h = Headless::new(LightcraftApp::new(s, Services::default()), [1200.0, 900.0], 1.0);
    h.settle(T);
    h.app.ui.settings.confirm_delete = true;
    h.app.run("library.select", json!({"ids": [ids[0].0]})).unwrap();
    (h, ids[0], ids[1], dir)
}

fn gone(h: &Headless, id: PhotoId) -> bool {
    h.app.session.catalog.photo(id).unwrap().deleted
}

#[test]
fn deleting_the_jpegs_of_pairs_asks_first() {
    let (mut h, raw, jpg, _dir) = with_pair("asks");
    crate::menubar::run_item(&mut h.app, "photo.deletePairJpegs", json!({})).unwrap();
    assert_eq!(h.app.ui.dialog, Some(Dialog::ConfirmDelete { count: 1 }));
    assert!(!gone(&h, jpg));
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(gone(&h, jpg) && !gone(&h, raw));
}

/// A JPEG with edits is no part of the question, and the notice says that it stays.
#[test]
fn a_jpeg_with_edits_is_not_asked_about_and_said_to_stay() {
    let (mut h, raw, jpg, _dir) = with_pair("edited");
    h.app.run("library.select", json!({"ids": [jpg.0]})).unwrap();
    h.app.run("develop.set", json!({"control": "light.exposure", "value": 1.0})).unwrap();
    h.app.run("library.select", json!({"ids": [raw.0]})).unwrap();
    crate::menubar::run_item(&mut h.app, "photo.deletePairJpegs", json!({})).unwrap();
    assert_eq!(h.app.ui.dialog, None);
    assert!(!gone(&h, jpg));
    let said = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert!(said.contains("1 kept") && said.contains("edits"), "{said}");
}

/// The answer is about the photos asked about: a JPEG stacked with the raw while the question is open stays.
#[test]
fn a_photo_stacked_while_the_question_is_open_is_not_deleted() {
    let (mut h, raw, jpg, _dir) = with_pair("stacked");
    crate::menubar::run_item(&mut h.app, "photo.delete", json!({})).unwrap();
    assert_eq!(h.app.ui.dialog, Some(Dialog::ConfirmDelete { count: 1 }));
    h.app.run("stack.rawJpegPairs", json!({"all": true})).unwrap();
    h.request("ui.dialog.confirm", json!({}), T);
    assert!(gone(&h, raw) && !gone(&h, jpg));
}

/// Changing a setting while the question is open leaves it about the same photos, and a question that lost them deletes
/// nothing, least of all what is selected.
#[test]
fn the_delete_question_never_falls_back_to_the_selection() {
    let (mut h, raw, jpg, _dir) = with_pair("ui-set");
    crate::menubar::run_item(&mut h.app, "photo.deletePairJpegs", json!({})).unwrap();
    let r = h.request("ui.set", json!({"histogram": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.request("ui.dialog.confirm", json!({}), T);
    assert!(gone(&h, jpg) && !gone(&h, raw));

    h.app.ui.dialog = Some(Dialog::ConfirmDelete { count: 1 });
    h.app.ui.delete_asked = None;
    h.request("ui.dialog.confirm", json!({}), T);
    assert!(!gone(&h, raw));
}

/// Move Files to Trash…, the question's other answer, is about the JPEGs too, not about the selected raw.
#[cfg(unix)]
#[test]
fn the_trash_answer_to_deleting_jpegs_is_about_the_jpegs() {
    use crate::panels::trash_files::TrashAsk;
    let (mut h, _, jpg, _dir) = with_pair("trash");
    h.app.run("stack.rawJpegPairs", json!({"all": true})).unwrap();
    crate::menubar::run_item(&mut h.app, "photo.deletePairJpegs", json!({})).unwrap();
    h.settle(T);
    let r = h.request("ui.clickWidget", json!({"id": "button:dialogTrashFiles"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    assert!(matches!(&h.app.ui.dialog, Some(Dialog::TrashFiles(TrashAsk::Trash { ids, .. })) if *ids == [jpg.0]), "{:?}", h.app.ui.dialog);
}

/// The raw goes while Move Files to Trash is asked about the JPEGs: the JPEG's file stays.
#[cfg(unix)]
#[test]
fn a_raw_that_goes_during_the_trash_question_keeps_its_jpeg() {
    let (mut h, _, jpg, dir) = with_pair("trash-gone");
    h.app.session.trash = super::trash_files::folder_trash(&dir.0.join("bin"));
    crate::menubar::run_item(&mut h.app, "photo.deletePairJpegs", json!({})).unwrap();
    h.settle(T);
    let r = h.request("ui.clickWidget", json!({"id": "button:dialogTrashFiles"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    std::fs::remove_file(dir.0.join("DSC_1.NEF")).unwrap();
    // (the button waits a moment after the question before it, and for the check of the files)
    assert!(h.step_until(T, |h| matches!(&h.app.ui.dialog, Some(Dialog::TrashFiles(ask)) if crate::panels::trash_files::armed(&h.app, ask))));
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(T, |h| h.app.ui.dialog.is_none() && h.app.trash_run.is_none() && h.app.ui.toast.is_some()));
    assert!(dir.0.join("DSC_1.JPG").exists() && h.app.session.catalog.photo(jpg).is_some());
}

/// The raw goes while the question is open: the answer keeps the JPEG.
#[test]
fn a_raw_that_goes_during_the_delete_question_keeps_its_jpeg() {
    let (mut h, _, jpg, dir) = with_pair("gone");
    crate::menubar::run_item(&mut h.app, "photo.deletePairJpegs", json!({})).unwrap();
    std::fs::remove_file(dir.0.join("DSC_1.NEF")).unwrap();
    h.request("ui.dialog.confirm", json!({}), T);
    assert!(!gone(&h, jpg));
}

/// The setting on, the menu never deletes unasked, also when the raw's file can't be seen at that moment: it is read when
/// the answer comes.
#[test]
fn deleting_jpegs_asks_even_while_the_raw_is_away() {
    let (mut h, _, jpg, dir) = with_pair("away");
    std::fs::remove_file(dir.0.join("DSC_1.NEF")).unwrap();
    crate::menubar::run_item(&mut h.app, "photo.deletePairJpegs", json!({})).unwrap();
    assert_eq!(h.app.ui.dialog, Some(Dialog::ConfirmDelete { count: 1 }));
    std::fs::write(dir.0.join("DSC_1.NEF"), super::dng_redo::bayer_raw()).unwrap();
    assert!(!gone(&h, jpg));
}

/// The reviewed raw leaves the library while the question is open and another of its name is there: nothing is deleted.
#[test]
fn another_raw_during_the_delete_question_keeps_the_jpeg() {
    let (mut h, raw, jpg, _dir) = with_pair("substituted");
    crate::menubar::run_item(&mut h.app, "photo.deletePairJpegs", json!({})).unwrap();
    let catalog = &mut h.app.session.catalog;
    let mut other = Photo::clone(catalog.photo(raw).unwrap());
    other.id = catalog.alloc_photo_id();
    catalog.apply(Op::RemovePhoto { id: raw }).unwrap();
    catalog.apply(Op::AddPhoto { photo: Box::new(other) }).unwrap();
    h.request("ui.dialog.confirm", json!({}), T);
    assert!(!gone(&h, jpg));
}

/// A photo relinked while the question is open is another file under the same id: the answer deletes nothing.
#[test]
fn a_photo_relinked_during_the_delete_question_is_not_deleted() {
    for command in ["photo.deletePairJpegs", "photo.delete"] {
        let (mut h, raw, jpg, dir) = with_pair("relinked");
        h.app.run("stack.rawJpegPairs", json!({"all": true})).unwrap();
        crate::menubar::run_item(&mut h.app, command, json!({})).unwrap();
        let other = dir.0.join("OTHER.JPG");
        std::fs::write(&other, "x").unwrap();
        let source = Source::File { path: other.to_string_lossy().to_string() };
        h.app.session.catalog.apply(Op::SetFile { id: jpg, file_name: "OTHER.JPG".into(), source }).unwrap();
        h.settle(T);
        h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
        h.settle(T);
        assert!(!gone(&h, jpg) && !gone(&h, raw), "{command}");
        let said = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
        assert!(said.contains("nothing was deleted"), "{command}: it says why, got {said:?}");
    }
}

/// Renaming the raw ends the pair: the picked JPEG that was under it is counted among the Picks from then on.
#[test]
fn the_picks_count_follows_a_rename_that_ends_a_pair() {
    let (mut h, raw, jpg, dir) = with_pair("picks");
    let app = &mut h.app;
    app.run("stack.rawJpegPairs", json!({"all": true})).unwrap();
    let before = app.caches.counts(&app.session.catalog).picks;
    app.session.catalog.apply(Op::SetFlag { id: raw, flag: lightcraft_catalog::Flag::None }).unwrap();
    app.session.catalog.apply(Op::SetFlag { id: jpg, flag: lightcraft_catalog::Flag::Pick }).unwrap();
    let paired = app.caches.counts(&app.session.catalog).picks;
    assert!(paired <= before);
    let source = Source::File { path: dir.0.join("Pier.NEF").to_string_lossy().to_string() };
    app.session.catalog.apply(Op::SetFile { id: raw, file_name: "Pier.NEF".into(), source }).unwrap();
    assert_eq!(app.caches.counts(&app.session.catalog).picks, paired + 1);
}

/// A pair grouped by hand is one by its files' dates, so moving the raw's date parts the two: the picked JPEG under it
/// counts among the Picks from then on, and no more once that is undone.
#[test]
fn the_picks_count_follows_a_date_that_ends_a_pair() {
    let (mut h, raw, jpg, _dir) = with_pair("picks-date");
    let app = &mut h.app;
    app.session.catalog.apply(Op::SetFlag { id: raw, flag: lightcraft_catalog::Flag::None }).unwrap();
    app.session.catalog.apply(Op::SetFlag { id: jpg, flag: lightcraft_catalog::Flag::Pick }).unwrap();
    app.run("stack.group", json!({"ids": [raw.0, jpg.0], "top": raw.0})).unwrap();
    app.run("stack.collapseAll", json!({})).unwrap();
    let paired = app.caches.counts(&app.session.catalog).picks;
    app.run("photo.setCaptureTime", json!({"ids": [raw.0], "shift": 3600})).unwrap();
    assert_eq!(app.caches.counts(&app.session.catalog).picks, paired + 1);
    app.run("edit.undo", json!({})).unwrap();
    assert_eq!(app.caches.counts(&app.session.catalog).picks, paired);
}

/// An import that adds a pair and stacks it is one undo step, also when the history is (nearly) full and drops an old step
/// for each new one.
#[test]
fn an_import_that_stacks_a_pair_is_one_undo_step_at_the_history_cap() {
    let dir = Shoot(std::env::temp_dir().join(format!("lc-ui-rawjpeg-cap-{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    std::fs::write(dir.0.join("DSC_1.DNG"), super::dng_redo::bayer_raw()).unwrap();
    let px = [120u8; 12 * 8 * 3];
    let image = lightcraft_codecs::EncodeImage::new(12, 8, 3, lightcraft_codecs::Samples::U8(&px));
    let jpeg = lightcraft_codecs::encode_jpeg(&image, 90, Default::default(), &Default::default()).unwrap();
    std::fs::write(dir.0.join("DSC_1.JPG"), jpeg).unwrap();
    for room in [1, 0] {
        let mut s = lightcraft_engine::Session::with_demo().with_fs();
        s.execute("library.preferences", &json!({"import": {"pairRawJpeg": true}})).unwrap();
        let id = s.visible_cloned()[0];
        let commit = |s: &mut lightcraft_engine::Session, n: u8| s.commit("Old", Op::SetRating { id, rating: n % 5 }).unwrap();
        let mut n = 0u8;
        let cap = loop {
            let before = s.undo.len();
            n = n.wrapping_add(1);
            commit(&mut s, n);
            if s.undo.len() == before {
                break before;
            }
        };
        for _ in 0..room {
            s.execute("edit.undo", &json!({})).unwrap();
        }
        assert_eq!(s.undo.len(), cap - room);
        let photos = s.catalog.len();
        let mut h = Headless::new(LightcraftApp::new(s, Services::default()), [1200.0, 900.0], 1.0);
        crate::import::start_paths(&mut h.app, vec![dir.0.to_string_lossy().to_string()]).unwrap();
        assert!(h.step_until(T, |h| h.app.import.is_none()));
        let stacks = |h: &Headless| h.app.session.catalog.stacks().count();
        assert_eq!((h.app.session.catalog.len(), stacks(&h)), (photos + 2, 1), "room: {room}");
        h.app.run("edit.undo", json!({})).unwrap();
        assert_eq!((h.app.session.catalog.len(), stacks(&h)), (photos, 0), "room: {room}");
        h.app.run("edit.redo", json!({})).unwrap();
        assert_eq!((h.app.session.catalog.len(), stacks(&h)), (photos + 2, 1), "room: {room}");
    }
}

/// The raws are read off the window's thread: the command answers at once, under a row that can stop, and nothing goes
/// before the reading is done. Its Redo reads them the same way.
#[test]
fn the_raws_are_read_in_the_background_before_their_jpegs_go() {
    let (mut h, raw, jpg, dir) = with_pair("background");
    h.app.ui.settings.confirm_delete = false;
    let delete = |h: &mut Headless| h.app.run("photo.deletePairJpegs", json!({})).unwrap();
    assert_eq!(delete(&mut h)["pending"], true);
    let row = h.app.session.activity.list().into_iter().find(|t| t.kind == "checkRaws").expect("a row");
    assert!(row.cancellable && !gone(&h, jpg));
    h.app.session.activity.cancel(row.id).unwrap();
    h.settle(T);
    assert!(!gone(&h, jpg), "stopped: nothing was deleted");

    // a control request is answered with what was done, once it is
    let r = h.request("engine.execute", json!({"command": "photo.deletePairJpegs"}), T);
    assert_eq!(r["result"], json!({"changed": 1, "kept": 0}), "{r}");
    assert!(gone(&h, jpg) && !gone(&h, raw));

    h.app.run("edit.undo", json!({})).unwrap();
    assert_eq!(h.app.run("edit.redo", json!({})).unwrap()["pending"], true);
    assert!(!gone(&h, jpg));
    h.settle(T);
    assert!(gone(&h, jpg));
    h.app.run("edit.undo", json!({})).unwrap();
    std::fs::write(dir.0.join("DSC_1.NEF"), "y").unwrap();
    let r = h.request("engine.execute", json!({"command": "edit.redo"}), T);
    assert!(r["ok"] == false && !gone(&h, jpg), "{r}");
}

/// The Erase question, for a JPEG on a disk without a Trash, reads the raw in the background too, and erases only if it
/// still holds what the library recorded.
#[cfg(unix)]
#[test]
fn erasing_after_the_trash_question_reads_the_raw_in_the_background() {
    for unchanged in [true, false] {
        let (mut h, raw, jpg, dir) = with_pair(if unchanged { "erase" } else { "erase-changed" });
        // (a `nas` folder is on a disk without a Trash)
        let nas = dir.0.join("nas");
        std::fs::create_dir_all(&nas).unwrap();
        for id in [raw, jpg] {
            let mut p = Photo::clone(h.app.session.catalog.photo(id).unwrap());
            let path = nas.join(&p.file_name);
            std::fs::rename(dir.0.join(&p.file_name), &path).unwrap();
            p.source = Source::File { path: path.to_string_lossy().to_string() };
            h.app.session.catalog.apply(Op::RemovePhoto { id }).unwrap();
            h.app.session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        }
        h.app.session.trash = super::trash_files::folder_trash(&dir.0.join("bin"));
        crate::menubar::run_item(&mut h.app, "photo.deletePairJpegs", json!({})).unwrap();
        h.settle(T);
        h.request("ui.clickWidget", json!({"id": "button:dialogTrashFiles"}), T);
        assert!(h.step_until(T, |h| matches!(&h.app.ui.dialog, Some(Dialog::TrashFiles(ask)) if crate::panels::trash_files::armed(&h.app, ask))));
        h.request("ui.dialog.confirm", json!({}), T);
        assert!(h.step_until(T, |h| h.app.trash_run.is_none() && h.app.ui.dialog.is_some()), "the Erase question");
        super::trash_files::wait_for_erase(&mut h);
        if !unchanged {
            std::fs::write(nas.join("DSC_1.NEF"), "y").unwrap();
        }
        let r = h.request("ui.dialog.confirm", json!({}), T);
        assert_eq!(r["ok"], unchanged, "{r}");
        h.settle(T);
        assert_eq!(nas.join("DSC_1.JPG").exists(), !unchanged);
        assert_eq!(h.app.session.catalog.photo(jpg).is_some(), !unchanged);
    }
}
