//! Delete from Disk (`photo.deleteFromDisk`): erasing the selected original files from disk
//! after one confirmation, and taking their catalog records out without an undo step.
//!
//! Scenarios:
//! - Asking never deletes anything: the command answers `confirmationRequired` and opens a
//!   confirmation showing the first path and how many more it covers. An automation client answers it through the dialog channel:
//!   `ui.dialog.cancel` declines and leaves every file and record; `ui.dialog.confirm` erases
//!   the original files and removes their catalog records.
//! - A confirmed deletion is final: it leaves no undo step, and older undo steps that name the
//!   deleted photo are dropped, so Undo cannot bring back a record whose original is gone. Undo
//!   steps about other photos stay usable.
//! - Photos in Recently Deleted can still have their originals deleted from disk; demo scenes
//!   have no original and are skipped.
//! - A file that cannot be removed keeps its photo in the library.

use std::path::{Path, PathBuf};
use std::time::Duration;

use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// A scratch folder that goes away with the test, however it ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("lc-ui-disk-delete-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
    fn file(&self, rel: &str) -> String {
        let p = self.0.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, b"original").unwrap();
        p.to_string_lossy().to_string()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn ask(h: &mut Headless, method: &str, params: Value) -> Value {
    let r = h.request(method, params.clone(), T);
    assert_eq!(r["ok"], true, "{method} {params}: {r}");
    h.settle(SETTLE);
    r
}

fn run(h: &mut Headless, command: &str, params: Value) -> Value {
    ask(h, "engine.execute", json!({"command": command, "params": params}))["result"].clone()
}

fn invoke(h: &mut Headless, id: &str) -> Value {
    ask(h, "ui.menu.invoke", json!({"id": id}))
}

fn approve(asked: &Value) -> Value {
    json!({"requestId": asked["result"]["requestId"].as_str().expect("delete request ID")})
}

fn in_library(h: &Headless, id: u64) -> bool {
    h.app.session.catalog.photo(PhotoId(id)).is_some()
}

fn exists(path: &str) -> bool {
    Path::new(path).exists()
}

fn toast(h: &Headless) -> String {
    h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default()
}

/// The app showing a library of the files `files` (made in `dir`) followed by demo scenes
/// (no original), with the first photo selected.
fn app(dir: &Scratch, files: &[&str]) -> (Headless, Vec<u64>, Vec<String>) {
    app_with(dir, files, 0)
}

fn app_with(dir: &Scratch, files: &[&str], demos: u32) -> (Headless, Vec<u64>, Vec<String>) {
    let mut session = lightcraft_engine::Session::new();
    let mut ids = Vec::new();
    let mut paths = Vec::new();
    for rel in files {
        let path = dir.file(rel);
        let id = session.catalog.alloc_photo_id();
        let name = Path::new(&path).file_name().unwrap().to_string_lossy().to_string();
        let photo = Photo::new(id, Source::File { path: path.clone() }, &name, "JPEG", 60, 40, "2026-01-01T10:00:00");
        session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        ids.push(id.0);
        paths.push(path);
    }
    for scene in 1..=demos {
        let id = session.catalog.alloc_photo_id();
        let photo = Photo::new(id, Source::Demo { scene }, "demo", "Demo", 60, 40, "2026-01-01T10:00:00");
        session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        ids.push(id.0);
    }
    let png = |img: &lightcraft_raster::Rgba8| {
        lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(img), &lightcraft_codecs::EncodeMeta::default()).unwrap_or_default()
    };
    let services = Services {
        png: Some(Box::new(png)),
        write: Some(Box::new(|p: &str, b: &[u8]| std::fs::write(p, b).map_err(|e| e.to_string()))),
        write_new: Some(Box::new(lightcraft_engine::export::write_file_new)),
        ..Default::default()
    };
    let app = LightcraftApp::new(session, services);
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    ask(&mut h, "ui.set", json!({"view": "photoGrid"}));
    run(&mut h, "library.select", json!({"ids": [ids[0]]}));
    (h, ids, paths)
}

#[test]
fn asks_first_and_automation_confirms_or_declines_through_the_dialog() {
    let dir = Scratch::new("confirm");
    let (mut h, ids, paths) = app(&dir, &["a.jpg", "b.jpg"]);
    assert_eq!(crate::shortcuts::shortcut_of(&h.app.ui.settings.keymap, "photo.deleteFromDisk"), Some("Shift+Delete"));

    let asked = invoke(&mut h, "photo.deleteFromDisk");
    assert_eq!(asked["result"]["confirmationRequired"], true);
    assert_eq!(asked["result"]["count"], 1);
    assert_eq!(asked["result"]["skippedNoOriginal"], 0);
    let Some(Dialog::ConfirmDeleteFromDisk { originals, .. }) = &h.app.ui.dialog else {
        panic!("no disk deletion confirmation: {:?}", h.app.ui.dialog);
    };
    assert_eq!(originals.len(), 1);
    assert_eq!(originals[0].id.0, ids[0]);
    assert_eq!(originals[0].path, paths[0]);
    assert!(in_library(&h, ids[0]) && exists(&paths[0]), "asking deletes nothing");

    if let Some(p) = std::env::var_os("LIGHTCRAFT_TEST_SHOTS") {
        h.view.ctx.enable_accesskit();
        let r =
            h.request("ui.screenshot", json!({"path": Path::new(&p).join("delete-from-disk-confirm.png").to_string_lossy(), "headless": true}), T);
        assert_eq!(r["ok"], true, "{r}");
        let tree = h.view.accesskit.as_ref().expect("dialog accessibility tree");
        assert!(tree.nodes.iter().any(|(_, node)| {
            matches!(node.role(), egui::accesskit::Role::Dialog | egui::accesskit::Role::AlertDialog)
                && node.label() == Some("Permanently Delete Originals")
        }));
    }

    // Automation declines with ui.dialog.cancel: every file and record stays.
    ask(&mut h, "ui.dialog.cancel", approve(&asked));
    assert_eq!(h.app.ui.dialog, None);
    assert!(in_library(&h, ids[0]) && exists(&paths[0]), "Cancel leaves the file and its record");

    // Asking again and confirming with ui.dialog.confirm erases the file and its record.
    let asked = invoke(&mut h, "photo.deleteFromDisk");
    assert_eq!(asked["result"]["confirmationRequired"], true);
    let confirmed = ask(&mut h, "ui.dialog.confirm", approve(&asked));
    assert_eq!(confirmed["result"], json!({"deletedFromDisk": 1}));
    assert_eq!(h.app.ui.dialog, None);
    assert!(!exists(&paths[0]) && !in_library(&h, ids[0]), "confirm erases the original and removes its record");
    assert!(exists(&paths[1]) && in_library(&h, ids[1]), "unselected photos are untouched");

    // The dialog's own button does the same and says what it did.
    run(&mut h, "library.select", json!({"ids": [ids[1]]}));
    let asked = invoke(&mut h, "photo.deleteFromDisk");
    assert_eq!(asked["result"]["confirmationRequired"], true);
    let clicked = ask(&mut h, "ui.clickWidget", json!({"id": "button:dialogOk"}));
    assert_eq!(clicked["ok"], true, "{clicked}");
    assert!(!exists(&paths[1]) && !in_library(&h, ids[1]));
    assert!(toast(&h).contains("Permanently deleted"), "it says what it did: {:?}", toast(&h));
}

#[test]
fn undo_cannot_bring_back_a_photo_whose_original_was_deleted_from_disk() {
    let dir = Scratch::new("undo");
    let (mut h, ids, paths) = app(&dir, &["a.jpg", "b.jpg"]);
    // A history step about the other photo stays usable; steps about the deleted photo go.
    run(&mut h, "photo.rate", json!({"ids": [ids[1]], "rating": 3}));
    run(&mut h, "photo.rate", json!({"ids": [ids[0]], "rating": 4}));
    run(&mut h, "photo.delete", json!({"ids": [ids[0]]}));
    assert_eq!(h.app.session.undo.len(), 3);

    run(&mut h, "library.source", json!({"kind": "recentlyDeleted"}));
    run(&mut h, "library.select", json!({"ids": [ids[0]]}));
    let asked = invoke(&mut h, "photo.deleteFromDisk");
    assert_eq!(asked["result"]["confirmationRequired"], true);
    assert_eq!(ask(&mut h, "ui.dialog.confirm", approve(&asked))["result"], json!({"deletedFromDisk": 1}));
    assert!(!exists(&paths[0]) && !in_library(&h, ids[0]));

    // No undo step of its own and none left naming the gone photo: Undo cannot bring the record back.
    assert_eq!(h.app.session.undo.len(), 1, "only the step about the other photo is left");
    assert!(h.app.session.redo.is_empty(), "the redo stack is cleared as a commit's is");
    // Undo works for the photo that is still in the library and leaves the gone one gone.
    run(&mut h, "edit.undo", json!({}));
    assert_eq!(h.app.session.catalog.photo(PhotoId(ids[1])).unwrap().rating, 0);
    assert!(!in_library(&h, ids[0]), "Undo never brings back a record whose original is gone");
    assert!(h.app.run("edit.undo", json!({})).is_err(), "there is nothing left to undo about the deleted photo");
    assert!(!in_library(&h, ids[0]));
}

#[test]
fn recently_deleted_photo_can_delete_its_original_from_disk() {
    let dir = Scratch::new("recently-deleted");
    let (mut h, ids, paths) = app(&dir, &["a.jpg"]);
    run(&mut h, "photo.delete", json!({"ids": [ids[0]]}));
    run(&mut h, "library.source", json!({"kind": "recentlyDeleted"}));
    run(&mut h, "library.select", json!({"ids": [ids[0]]}));
    assert!(h.app.session.catalog.photo(PhotoId(ids[0])).unwrap().deleted);
    assert!(crate::menus::ui_enabled(&h.app, "photo.deleteFromDisk"));
    let asked = invoke(&mut h, "photo.deleteFromDisk");
    assert_eq!(asked["result"]["confirmationRequired"], true);
    assert!(exists(&paths[0]), "choosing the menu item only opens a confirmation");
    assert_eq!(ask(&mut h, "ui.dialog.confirm", approve(&asked))["result"], json!({"deletedFromDisk": 1}));
    assert!(!exists(&paths[0]), "the original on disk is gone");
    assert!(!in_library(&h, ids[0]), "its catalog record is gone too");
}

#[test]
fn mixed_selection_skips_demo_scenes_and_deletes_real_files_only() {
    let dir = Scratch::new("mixed");
    let (mut h, ids, paths) = app_with(&dir, &["a.jpg"], 1);
    run(&mut h, "library.source", json!({"kind": "recentlyDeleted"}));
    // Both in Recently Deleted: the real photo (1) and the demo scene (2).
    run(&mut h, "photo.delete", json!({"ids": ids}));
    run(&mut h, "library.select", json!({"ids": ids}));
    assert!(crate::menus::ui_enabled(&h.app, "photo.deleteFromDisk"));
    let asked = invoke(&mut h, "photo.deleteFromDisk");
    assert_eq!(asked["result"]["confirmationRequired"], true);
    assert_eq!(asked["result"]["count"], 1);
    assert_eq!(asked["result"]["skippedNoOriginal"], 1);
    assert!(exists(&paths[0]));
    let Some(Dialog::ConfirmDeleteFromDisk { originals, .. }) = &h.app.ui.dialog else {
        panic!("no confirmation for the single real original");
    };
    assert_eq!(originals.len(), 1);
    assert_eq!(originals[0].id.0, ids[0]);
    assert_eq!(ask(&mut h, "ui.dialog.confirm", approve(&asked))["result"], json!({"deletedFromDisk": 1}));
    assert!(!exists(&paths[0]) && !in_library(&h, ids[0]));
    assert!(in_library(&h, ids[1]), "demo scenes have no disk original and remain untouched");
}

#[test]
fn demo_only_selection_does_not_open_a_confirmation() {
    let dir = Scratch::new("demo");
    let (mut h, _, _) = app_with(&dir, &[], 1);
    let refused = h.request("ui.menu.invoke", json!({"id": "photo.deleteFromDisk"}), T);
    assert_eq!(refused["ok"], false, "{refused}");
    assert!(h.app.ui.dialog.is_none());
}

#[test]
fn failed_file_removal_keeps_photo_in_catalog() {
    let dir = Scratch::new("failed");
    let (mut h, ids, paths) = app(&dir, &["a.jpg"]);
    let asked = invoke(&mut h, "photo.deleteFromDisk");
    assert_eq!(asked["result"]["confirmationRequired"], true);
    // The original disappears before confirmation: there is nothing left to erase, so the
    // photo stays in the library with an explanation instead of a dangling record.
    std::fs::remove_file(&paths[0]).unwrap();
    let confirmed = h.request("ui.dialog.confirm", approve(&asked), T);
    assert_eq!(confirmed["ok"], false, "the failed removal is reported: {confirmed}");
    assert!(confirmed["error"].as_str().unwrap_or_default().contains("remain in the library"), "{confirmed}");
    assert!(in_library(&h, ids[0]), "a photo whose file could not be removed stays in the library");
    assert_eq!(h.request("ui.deleteFromDisk.result", approve(&asked), T), confirmed);
}

#[test]
fn stale_and_parameterless_dialog_actions_cannot_affect_a_replacement_request() {
    let dir = Scratch::new("stale");
    let (mut h, ids, paths) = app(&dir, &["a.jpg", "b.jpg"]);
    let first = invoke(&mut h, "photo.deleteFromDisk");
    run(&mut h, "library.select", json!({"ids": [ids[1]]}));
    let second = invoke(&mut h, "photo.deleteFromDisk");

    for method in ["ui.dialog.confirm", "ui.dialog.cancel"] {
        for invalid in [json!({}), json!({"requestId": 42})] {
            let missing = h.request(method, invalid, T);
            assert_eq!(missing["ok"], false, "{method}: {missing}");
            assert!(missing["error"].as_str().unwrap_or_default().contains("requestId"), "{missing}");
        }
        let stale = h.request(method, approve(&first), T);
        assert_eq!(stale["ok"], false, "{method}: {stale}");
        assert!(stale["error"].as_str().unwrap_or_default().contains("no longer open"), "{stale}");
    }
    assert!(paths.iter().all(|path| exists(path)));

    // Selection can change without redirecting the approved request.
    run(&mut h, "library.select", json!({"ids": [ids[0]]}));
    let actual = ask(&mut h, "ui.dialog.confirm", approve(&second));
    assert_eq!(actual["result"]["deletedFromDisk"], 1);
    assert!(exists(&paths[0]) && in_library(&h, ids[0]));
    assert!(!exists(&paths[1]) && !in_library(&h, ids[1]));

    h.app.ui.dialog = Some(Dialog::ConfirmDelete { count: 1 });
    for method in ["ui.dialog.confirm", "ui.dialog.cancel"] {
        let replayed = h.request(method, approve(&second), T);
        assert_eq!(replayed["ok"], false, "{method}: {replayed}");
        assert!(matches!(h.app.ui.dialog, Some(Dialog::ConfirmDelete { .. })));
    }
}

#[test]
fn replaced_original_is_kept_and_other_approved_files_are_erased() {
    let dir = Scratch::new("replaced");
    let (mut h, ids, paths) = app(&dir, &["a.jpg", "b.jpg"]);
    run(&mut h, "library.select", json!({"ids": ids}));
    let asked = invoke(&mut h, "photo.deleteFromDisk");
    assert_eq!(asked["result"]["count"], 2);

    // Keep the old inode alive while putting a different file of the same length at its path.
    let old = dir.0.join("parked.jpg");
    std::fs::rename(&paths[0], &old).unwrap();
    std::fs::write(&paths[0], b"replaced").unwrap();

    h.view.ctx.enable_accesskit();
    let confirmed = h.request("ui.dialog.confirm", approve(&asked), T);
    assert_eq!(confirmed["ok"], false, "{confirmed}");
    let error = confirmed["error"].as_str().expect("partial failure");
    h.step();
    h.step();
    let tree = h.view.accesskit.as_ref().expect("result accessibility tree");
    assert!(tree.nodes.iter().any(|(_, node)| node.live() == Some(egui::accesskit::Live::Polite) && node.value() == Some(error)));
    assert!(error.contains("Deleted 1 original"), "{error}");
    assert!(error.contains(&paths[0]) && error.contains("changed"), "{error}");
    assert_eq!(std::fs::read(&paths[0]).unwrap(), b"replaced");
    assert!(in_library(&h, ids[0]));
    assert!(!exists(&paths[1]) && !in_library(&h, ids[1]));
}

#[cfg(unix)]
#[test]
fn shared_original_through_a_parent_symlink_blocks_request_and_confirmation() {
    let dir = Scratch::new("shared");
    let (mut h, ids, paths) = app(&dir, &["real/a.jpg", "alias/a.jpg"]);
    let asked = invoke(&mut h, "photo.deleteFromDisk");

    std::fs::remove_file(&paths[1]).unwrap();
    std::fs::remove_dir(dir.0.join("alias")).unwrap();
    std::os::unix::fs::symlink(dir.0.join("real"), dir.0.join("alias")).unwrap();

    let confirmed = h.request("ui.dialog.confirm", approve(&asked), T);
    assert_eq!(confirmed["ok"], false, "{confirmed}");
    assert!(confirmed["error"].as_str().unwrap_or_default().contains("referenced by another library photo"), "{confirmed}");
    let refused = h.request("ui.menu.invoke", json!({"id": "photo.deleteFromDisk"}), T);
    assert_eq!(refused["ok"], false, "{refused}");
    assert!(refused["error"].as_str().unwrap_or_default().contains("referenced by another library photo"), "{refused}");
    assert!(h.app.ui.dialog.is_none());
    assert!(paths.iter().all(|path| exists(path)));
    assert!(ids.iter().all(|&id| in_library(&h, id)));
}

/// A new catalog reference added after the worker took its snapshot must invalidate its result.
fn add_same_path(h: &mut Headless, path: &str) -> PhotoId {
    let id = h.app.session.catalog.alloc_photo_id();
    let photo = Photo::new(id, Source::File { path: path.to_owned() }, "shared.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
    h.app.session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    id
}

#[test]
fn request_waits_for_background_check_and_rejects_stale_references() {
    let dir = Scratch::new("stale-check-request");
    let (mut h, _, paths) = app(&dir, &["original.jpg"]);
    let ctx = h.view.ctx.clone();
    let (request, response) = crate::control::ControlRequest::new("engine.execute", json!({"command": "photo.deleteFromDisk"}));

    assert!(matches!(crate::control::handle(&mut h.app, &ctx, &request), crate::control::Outcome::Later));
    assert!(h.app.ui.dialog.is_none());
    assert!(response.try_recv().is_err());
    crate::tasks::wait_until_ready(&mut h.app, "Checking originals for deletion");
    add_same_path(&mut h, &paths[0]);
    crate::tasks::poll(&mut h.app, &ctx);

    let reply = response.try_recv().expect("check replied through the original request");
    assert_eq!(reply["ok"], false, "{reply}");
    assert!(reply["error"].as_str().unwrap_or_default().contains("file references changed"), "{reply}");
    assert!(h.app.ui.dialog.is_none());
    assert!(exists(&paths[0]));
}

#[test]
fn approval_waits_for_background_check_and_rejects_stale_references() {
    let dir = Scratch::new("stale-check-confirm");
    let (mut h, ids, paths) = app(&dir, &["original.jpg"]);
    let asked = invoke(&mut h, "photo.deleteFromDisk");
    let ctx = h.view.ctx.clone();
    let (request, response) = crate::control::ControlRequest::new("ui.dialog.confirm", approve(&asked));

    assert!(matches!(crate::control::handle(&mut h.app, &ctx, &request), crate::control::Outcome::Later));
    assert!(exists(&paths[0]));
    assert!(response.try_recv().is_err());
    crate::tasks::wait_until_ready(&mut h.app, "Checking originals for deletion");
    let alias = add_same_path(&mut h, &paths[0]);
    crate::tasks::poll(&mut h.app, &ctx);

    let reply = response.try_recv().expect("approval was refused through the original request");
    assert_eq!(reply["ok"], false, "{reply}");
    assert!(reply["error"].as_str().unwrap_or_default().contains("file references changed"), "{reply}");
    assert!(exists(&paths[0]) && in_library(&h, ids[0]) && in_library(&h, alias.0));
}

#[test]
fn cancelling_a_ready_approval_check_leaves_the_files_and_catalog_untouched() {
    let dir = Scratch::new("cancel-check");
    let (mut h, ids, paths) = app(&dir, &["original.jpg"]);
    let asked = invoke(&mut h, "photo.deleteFromDisk");
    let ctx = h.view.ctx.clone();
    let (request, response) = crate::control::ControlRequest::new("ui.dialog.confirm", approve(&asked));
    assert!(matches!(crate::control::handle(&mut h.app, &ctx, &request), crate::control::Outcome::Later));

    crate::tasks::wait_until_ready(&mut h.app, "Checking originals for deletion");
    let activity = h.app.session.activity.list();
    let task = activity.iter().find(|task| task.kind == "deleteFromDiskCheck").expect("approval check activity");
    h.app.session.activity.cancel(task.id).unwrap();
    crate::tasks::poll(&mut h.app, &ctx);

    let reply = response.try_recv().expect("cancellation replied through the original approval request");
    assert_eq!(reply["ok"], false, "{reply}");
    assert!(reply["error"].as_str().unwrap_or_default().contains("was stopped"), "{reply}");
    assert!(exists(&paths[0]) && in_library(&h, ids[0]));
}

fn finish_approval(h: &mut Headless, ctx: &egui::Context) {
    crate::tasks::poll(&mut h.app, ctx);
    crate::tasks::wait_until_ready(&mut h.app, "Deleting originals from disk");
    crate::tasks::poll(&mut h.app, ctx);
}

#[test]
fn approval_result_survives_a_caller_that_stopped_waiting() {
    let dir = Scratch::new("approval-timeout");
    let (mut h, ids, paths) = app(&dir, &["original.jpg"]);
    let asked = invoke(&mut h, "photo.deleteFromDisk");
    let params = approve(&asked);
    let ctx = h.view.ctx.clone();
    let (request, response) = crate::control::ControlRequest::new("ui.dialog.confirm", params.clone());
    assert!(matches!(crate::control::handle(&mut h.app, &ctx, &request), crate::control::Outcome::Later));
    drop(response);

    let (query, _) = crate::control::ControlRequest::new("ui.deleteFromDisk.result", params.clone());
    let crate::control::Outcome::Done(pending) = crate::control::handle(&mut h.app, &ctx, &query) else {
        panic!("the result lookup should reply immediately");
    };
    assert_eq!(pending, json!({"ok": true, "result": {"pending": true}}));

    crate::tasks::wait_until_ready(&mut h.app, "Checking originals for deletion");
    finish_approval(&mut h, &ctx);
    assert!(!exists(&paths[0]) && !in_library(&h, ids[0]));
    let final_reply = json!({"ok": true, "result": {"deletedFromDisk": 1}});
    assert_eq!(h.request("ui.deleteFromDisk.result", params.clone(), T), final_reply);

    std::fs::write(&paths[0], b"new original").unwrap();
    assert_eq!(h.request("ui.dialog.confirm", params.clone(), T)["ok"], false);
    assert_eq!(std::fs::read(&paths[0]).unwrap(), b"new original");
    assert_eq!(h.request("ui.deleteFromDisk.result", params, T), final_reply);
}

#[cfg(unix)]
fn assert_late_alias_is_refused(h: &mut Headless, ids: &[u64], paths: &[String], change_files: impl FnOnce()) {
    let asked = invoke(h, "photo.deleteFromDisk");
    let ctx = h.view.ctx.clone();
    let (request, response) = crate::control::ControlRequest::new("ui.dialog.confirm", approve(&asked));
    assert!(matches!(crate::control::handle(&mut h.app, &ctx, &request), crate::control::Outcome::Later));
    crate::tasks::wait_until_ready(&mut h.app, "Checking originals for deletion");

    // Change only the filesystem after the approval worker finishes, just before apply.
    let revision = h.app.session.catalog.revision;
    change_files();
    assert_eq!(h.app.session.catalog.revision, revision);
    assert!(response.try_recv().is_err());
    finish_approval(h, &ctx);

    let reply = response.try_recv().expect("approval was refused through the original request");
    assert_eq!(reply["ok"], false, "{reply}");
    assert!(reply["error"].as_str().unwrap_or_default().contains("referenced by another library photo"), "{reply}");
    assert!(paths.iter().all(|path| exists(path)));
    assert!(ids.iter().all(|&id| in_library(h, id)));
}

#[cfg(unix)]
fn replace_with_symlink(path: &Path, target: &Path) {
    std::fs::remove_file(path).unwrap();
    std::os::unix::fs::symlink(target, path).unwrap();
}

#[cfg(unix)]
#[test]
fn catalog_parent_symlink_retargeted_after_approval_scan_blocks_deletion() {
    let dir = Scratch::new("late-parent-alias");
    let (mut h, ids, paths) = app(&dir, &["first.jpg", "real/a.jpg", "alias/a.jpg"]);
    run(&mut h, "library.select", json!({"ids": &ids[..2]}));

    // The alias initially resolves to a distinct directory and file.
    dir.file("elsewhere/a.jpg");
    std::fs::remove_file(&paths[2]).unwrap();
    let link = dir.0.join("alias");
    std::fs::remove_dir(&link).unwrap();
    std::os::unix::fs::symlink(dir.0.join("elsewhere"), &link).unwrap();

    assert_late_alias_is_refused(&mut h, &ids, &paths, || replace_with_symlink(&link, &dir.0.join("real")));
}

#[cfg(unix)]
#[test]
fn catalog_leaf_symlink_with_a_different_name_retargeted_after_approval_scan_blocks_deletion() {
    let dir = Scratch::new("late-leaf-alias");
    let (mut h, ids, paths) = app(&dir, &["original.jpg", "different.jpg"]);
    let other = dir.file("elsewhere.jpg");
    let link = Path::new(&paths[1]);
    std::fs::remove_file(link).unwrap();
    std::os::unix::fs::symlink(other, link).unwrap();

    assert_late_alias_is_refused(&mut h, &ids, &paths, || replace_with_symlink(link, Path::new(&paths[0])));
}

#[cfg(unix)]
#[test]
fn replacing_an_unrelated_regular_file_with_a_link_after_the_scan_blocks_deletion() {
    let dir = Scratch::new("late-new-link");
    let (mut h, ids, paths) = app(&dir, &["original.jpg", "different.jpg"]);
    let folder = std::fs::File::open(&dir.0).unwrap();
    assert_late_alias_is_refused(&mut h, &ids, &paths, || {
        // Simulate a filesystem timestamp that cannot distinguish these two directory states.
        let modified = folder.metadata().unwrap().modified().unwrap();
        replace_with_symlink(Path::new(&paths[1]), Path::new(&paths[0]));
        folder.set_modified(modified).unwrap();
        assert_eq!(folder.metadata().unwrap().modified().unwrap(), modified);
    });
}

#[test]
fn unrelated_folder_content_changed_after_approval_scan_does_not_refuse_deletion() {
    let dir = Scratch::new("late-unrelated-file");
    let (mut h, ids, paths) = app(&dir, &["original.jpg", "other.jpg"]);
    let asked = invoke(&mut h, "photo.deleteFromDisk");
    let ctx = h.view.ctx.clone();
    let (request, response) = crate::control::ControlRequest::new("ui.dialog.confirm", approve(&asked));
    assert!(matches!(crate::control::handle(&mut h.app, &ctx, &request), crate::control::Outcome::Later));
    crate::tasks::wait_until_ready(&mut h.app, "Checking originals for deletion");
    let unrelated = dir.file("unrelated.jpg");
    finish_approval(&mut h, &ctx);

    let reply = response.try_recv().expect("erasure replied through the original approval request");
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["result"]["deletedFromDisk"], 1);
    assert!(!exists(&paths[0]) && !in_library(&h, ids[0]));
    assert!(exists(&unrelated) && exists(&paths[1]) && in_library(&h, ids[1]));
}

#[cfg(unix)]
#[test]
fn an_unverifiable_owner_after_approval_blocks_the_entire_batch() {
    let dir = Scratch::new("late-owner-error");
    let (mut h, ids, paths) = app(&dir, &["first.jpg", "second.jpg", "other.jpg"]);
    run(&mut h, "library.select", json!({"ids": &ids[..2]}));
    let asked = invoke(&mut h, "photo.deleteFromDisk");
    let ctx = h.view.ctx.clone();
    let (request, response) = crate::control::ControlRequest::new("ui.dialog.confirm", approve(&asked));
    assert!(matches!(crate::control::handle(&mut h.app, &ctx, &request), crate::control::Outcome::Later));
    crate::tasks::wait_until_ready(&mut h.app, "Checking originals for deletion");
    let owner = Path::new(&paths[2]);
    replace_with_symlink(owner, owner);
    finish_approval(&mut h, &ctx);

    let reply = response.try_recv().expect("guarded ownership error replied through the approval request");
    assert_eq!(reply["ok"], false, "{reply}");
    let error = reply["error"].as_str().unwrap_or_default();
    assert!(error.contains("Could not check whether") && error.contains(&paths[2]), "{reply}");
    assert!(paths[..2].iter().all(|path| exists(path)));
    assert!(ids.iter().all(|&id| in_library(&h, id)));
}
