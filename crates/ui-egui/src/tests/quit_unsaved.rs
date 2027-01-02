//! Issue #103: quitting with changes that couldn't be saved asks first (after one more try), and
//! settings-file problems found when the library opened are shown, not swallowed.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use lightcraft_catalog::{MemStore, Store};
use lightcraft_engine::library::LibraryStores;
use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

/// Every write fails while `fail` is set (an unplugged drive).
#[derive(Clone, Default)]
pub(super) struct Unplugged {
    files: MemStore,
    fail: Arc<AtomicBool>,
    /// As with a log written by a thread of its own: what it took already is held, and it says why.
    held: Arc<AtomicBool>,
    /// Accept the next append, but report its failure only when the log is flushed.
    delay_failure: Arc<AtomicBool>,
    in_flight: bool,
}

impl Unplugged {
    pub(super) fn unplug(&self) {
        self.fail.store(true, Ordering::SeqCst);
    }

    /// The drive goes away after the log took its records and before it wrote them.
    pub(super) fn unplug_with_records_held(&self) {
        self.held.store(true, Ordering::SeqCst);
        self.unplug();
    }

    /// The drive is back: writes work again.
    pub(super) fn plug(&self) {
        self.held.store(false, Ordering::SeqCst);
        self.fail.store(false, Ordering::SeqCst);
    }

    fn check(&self) -> std::io::Result<()> {
        if self.fail.load(Ordering::SeqCst) { Err(std::io::Error::other("drive unplugged")) } else { Ok(()) }
    }
}

impl Store for Unplugged {
    fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
        self.files.read(name)
    }
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.check()?;
        self.files.write_atomic(name, data)
    }
    fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.check()?;
        if self.delay_failure.swap(false, Ordering::SeqCst) {
            self.in_flight = true;
            self.unplug();
            return Ok(());
        }
        self.files.append(name, data)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        if std::mem::take(&mut self.in_flight) {
            self.unplug_with_records_held();
            return self.check();
        }
        Ok(())
    }
    fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
        self.files.truncate(name, len)
    }
    fn unwritten(&self) -> Option<(usize, String)> {
        self.held.load(Ordering::SeqCst).then(|| (1, "drive unplugged".into()))
    }
    fn describe(&self) -> String {
        "unplugged".into()
    }
}

fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

/// Click a widget and let the synthetic events (move, press, release) play out.
fn click(h: &mut Headless, id: &str) {
    // a window that just appeared is placed on its second frame
    h.step();
    h.step();
    assert_eq!(h.request("ui.clickWidget", json!({"id": id}), T)["ok"], true, "{id}");
    for _ in 0..4 {
        h.step();
    }
}

/// Leaving an edited photo saves an automatic version. A failed append leaves
/// the new selection in memory, so the rating target must still be on screen.
#[test]
fn compare_shows_the_new_active_photo_even_when_its_predecessor_could_not_be_saved() {
    let store = Unplugged::default();
    let mut s = lightcraft_engine::Session::new();
    let stores = LibraryStores { dir: "unplugged".into(), catalog: Box::new(store.clone()), files: Box::new(MemStore::new()), on_disk: false };
    s.open_library_in(stores, true).unwrap();
    let ids = s.visible_cloned()[..4].to_vec();
    let mut app = LightcraftApp::new(s, Services { png: None, ..Default::default() });
    app.run("library.select", json!({"ids": &ids[..2], "active": ids[0]})).unwrap();
    app.run("view.compare", json!({})).unwrap();
    app.run("library.select", json!({"ids": ids, "active": ids[1]})).unwrap();
    // Survey keeps every tile selected. Grid replaces the selection with the pair.
    for (next, keep) in [(ids[2], true), (ids[3], false)] {
        app.run("develop.set", json!({"control": "light.exposure", "value": 0.4})).unwrap();
        store.unplug();
        let err = app.run("compare.set", json!({"id": next, "keepSelection": keep})).unwrap_err();
        assert!(err.contains("drive unplugged"), "{err}");
        assert!(app.session.unsaved().is_some());
        assert_eq!(app.session.active(), Some(next));
        assert_eq!(app.ui.compare, Some((ids[0].0, next.0)));
        assert_eq!(app.session.selection.ids, if keep { ids.clone() } else { vec![ids[0], next] });
        store.fail.store(false, Ordering::SeqCst);
        app.run("photo.rate", json!({"rating": 4, "ids": [next]})).unwrap();
        assert!(app.session.unsaved().is_none());
    }
}

#[test]
fn an_open_album_editor_cannot_clear_a_matching_album_in_another_library() {
    let mut s = lightcraft_engine::Session::new();
    let open = |s: &mut lightcraft_engine::Session, dir: &str| {
        let stores = LibraryStores { dir: dir.into(), catalog: Box::new(MemStore::new()), files: Box::new(MemStore::new()), on_disk: false };
        s.open_library_in(stores, false).unwrap();
        s.execute("album.createSmart", &json!({"name":"Proofs","rules":{"jpegOnly":true}})).unwrap()["id"].as_u64().unwrap()
    };
    let id = open(&mut s, "first");
    let mut app = LightcraftApp::new(s, Services { png: None, ..Default::default() });
    app.run("dialog.smartAlbum", json!({"id":id})).unwrap();
    let mut dlg = app.ui.dialog.take().unwrap();
    let crate::state::Dialog::SmartRules { cleared, .. } = &mut dlg else { panic!("no editor") };
    cleared.jpeg = true;
    assert_eq!(open(&mut app.session, "second"), id);
    let read = |s: &lightcraft_engine::Session| s.catalog.album(lightcraft_catalog::AlbumId(id)).unwrap().clone();
    let other = read(&app.session);
    assert!(crate::dialogs::confirm_dialog(&mut app, &dlg).is_err());
    assert_eq!(read(&app.session), other);
}

#[test]
fn the_smart_album_editor_can_retry_its_own_unsaved_edit_but_not_overwrite_a_later_edit() {
    let store = Unplugged::default();
    let mut s = lightcraft_engine::Session::new();
    let stores = LibraryStores { dir: "edits".into(), catalog: Box::new(store.clone()), files: Box::new(MemStore::new()), on_disk: false };
    s.open_library_in(stores, false).unwrap();
    let id = s.execute("album.createSmart", &json!({"name":"Proofs","rules":{"jpegOnly":true}})).unwrap()["id"].as_u64().unwrap();
    let app = LightcraftApp::new(s, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 900.0], 1.0);
    h.app.run("dialog.smartAlbum", json!({"id":id})).unwrap();
    let Some(crate::state::Dialog::SmartRules { cleared, .. }) = &mut h.app.ui.dialog else { panic!("no editor") };
    cleared.jpeg = true;
    store.fail.store(true, Ordering::SeqCst);
    assert_eq!(h.request("ui.dialog.confirm", json!({}), T)["ok"], false);
    let album = |s: &lightcraft_engine::Session| s.catalog.album(lightcraft_catalog::AlbumId(id)).unwrap().clone();
    assert!(!album(&h.app.session).smart.unwrap().jpeg_only);
    assert!(h.app.session.unsaved().is_some());
    let commits = h.app.session.commits();
    assert_eq!(h.request("ui.dialog.confirm", json!({}), T)["ok"], false);
    store.fail.store(false, Ordering::SeqCst);
    let saved = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(saved["ok"], true, "{saved}");
    assert!(h.app.session.unsaved().is_none());
    assert_eq!(h.app.session.commits(), commits, "retry should not add an undo step");
    assert!(h.app.ui.dialog.is_none());

    h.app.run("dialog.smartAlbum", json!({"id":id})).unwrap();
    let Some(crate::state::Dialog::SmartRules { name, .. }) = &mut h.app.ui.dialog else { panic!("no editor") };
    *name = "Edited".into();
    store.fail.store(true, Ordering::SeqCst);
    assert_eq!(h.request("ui.dialog.confirm", json!({}), T)["ok"], false);
    assert_eq!(album(&h.app.session).name, "Edited");
    store.fail.store(false, Ordering::SeqCst);
    h.app.session.execute("album.setRules", &json!({"id":id,"rules":{"missing":"gps"}})).unwrap();
    let replacement = album(&h.app.session);
    assert_eq!(h.request("ui.dialog.confirm", json!({}), T)["ok"], false);
    assert_eq!(album(&h.app.session), replacement);
}

/// On GPU loss the renderer can stop before the exit hook gets another chance to save (#7193).
#[test]
fn closing_waits_for_a_retried_append_before_reporting_success() {
    let store = Unplugged::default();
    let mut s = lightcraft_engine::Session::new();
    let stores = LibraryStores { dir: "retry".into(), catalog: Box::new(store.clone()), files: Box::new(MemStore::new()), on_disk: false };
    s.open_library_in(stores, false).unwrap();
    let mut app = LightcraftApp::new(s, Services::default());
    store.unplug();
    let _ = app.session.execute("album.create", &json!({"name": "Kept"}));
    assert!(app.session.unsaved().is_some());

    store.plug();
    store.delay_failure.store(true, Ordering::SeqCst);
    let unsaved = crate::panels::notices::save_for_close(&mut app).unwrap_err();
    assert!(store.held.load(Ordering::SeqCst), "the retry reached the log but failed on flush");
    assert!(unsaved.error.contains("drive unplugged"), "{unsaved:?}");
}

#[test]
fn quitting_with_unsaved_changes_asks_first() {
    let store = Unplugged::default();
    let mut s = lightcraft_engine::Session::new();
    let stores = LibraryStores { dir: "unplugged".into(), catalog: Box::new(store.clone()), files: Box::new(MemStore::new()), on_disk: false };
    s.open_library_in(stores, false).unwrap();
    let app = LightcraftApp::new(s, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.step();
    // nothing unsaved: closing is fine
    assert!(crate::panels::notices::may_close(&mut h.app));

    store.unplug();
    let r = h.request("engine.execute", json!({"command": "album.create", "params": {"name": "Kept"}}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert!(!crate::panels::notices::may_close(&mut h.app), "retried, still failing: ask");
    h.step();
    let prompt = h.app.quit_prompt.clone().unwrap().text().to_string();
    assert!(prompt.contains("1 change couldn't be written to disk") && prompt.contains("drive unplugged"), "{prompt}");
    for b in ["button:quitRetry", "button:quitAnyway", "button:quitCancel"] {
        assert!(has(&h, b), "{b}");
    }
    assert_eq!(h.request("ui.inspect", json!({}), T)["result"]["quitPrompt"], json!(prompt));
    // Cancel: back to work, nothing quit
    click(&mut h, "button:quitCancel");
    assert!(h.app.quit_prompt.is_none() && !h.app.quit_confirmed);

    // the drive is back: Try Saving Again saves and quits
    assert!(!crate::panels::notices::may_close(&mut h.app));
    h.step();
    store.fail.store(false, Ordering::SeqCst);
    click(&mut h, "button:quitRetry");
    assert!(h.app.session.unsaved().is_none(), "saved");
    assert!(h.app.quit_prompt.is_none() && !h.app.quit_confirmed);

    // Quit Anyway is a deliberate choice
    store.unplug();
    let _ = h.request("engine.execute", json!({"command": "album.create", "params": {"name": "Lost"}}), T);
    assert!(!crate::panels::notices::may_close(&mut h.app));
    h.step();
    click(&mut h, "button:quitAnyway");
    assert!(h.app.quit_confirmed && crate::panels::notices::may_close(&mut h.app));
}

/// #6901: a quit is under way from the moment it is asked for (Quit, the control channel's
/// `app.quit`) until the person takes it back: while the prompt waits for an answer, and through
/// the close after Quit Anyway. Cancel ends it, so a later loss of the window's GPU device is not
/// taken for a quit.
#[test]
fn a_quit_is_under_way_until_it_is_taken_back() {
    let store = Unplugged::default();
    let mut s = lightcraft_engine::Session::new();
    let stores = LibraryStores { dir: "unplugged".into(), catalog: Box::new(store.clone()), files: Box::new(MemStore::new()), on_disk: false };
    s.open_library_in(stores, false).unwrap();
    let mut h = Headless::new(LightcraftApp::new(s, Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    h.step();
    assert!(!h.app.quitting());
    store.unplug();
    let _ = h.request("engine.execute", json!({"command": "album.create", "params": {"name": "Kept"}}), T);
    for answer in ["button:quitCancel", "button:quitAnyway"] {
        h.app.run("app.quit", json!({})).unwrap();
        assert!(h.app.quitting(), "asked, not run yet");
        // a pass that runs it: the window is told to close, and the close is not answered yet
        let ctx = h.view.ctx.clone();
        ctx.run_ui(egui::RawInput::default(), |ui| h.app.ui(ui)).drop_without_applying_deltas();
        assert!(!h.app.ui.quit && h.app.quitting(), "told to close ({answer})");
        // the window's close handler answers
        assert!(!crate::panels::notices::may_close(&mut h.app));
        assert!(h.step_until(T, |h| has(h, "button:quitCancel")));
        assert!(h.app.quitting(), "the close was refused to ask: still asked ({answer})");
        click(&mut h, answer);
        if answer == "button:quitCancel" {
            assert!(h.app.quit_prompt.is_none() && !h.quit_requested());
            assert!(!h.app.quitting(), "taken back");
        } else {
            assert!(h.step_until(T, Headless::quit_requested));
            assert!(h.app.quitting(), "closing");
        }
    }
}

/// Quit Anyway over running tasks gives up the files that wait to be imported, but the app may still ask about unsaved
/// changes: Cancel there keeps it running, so the files are imported after all (issue #6948).
#[test]
fn cancelling_the_unsaved_prompt_keeps_the_files_waiting_to_be_imported() {
    let store = Unplugged::default();
    let mut s = lightcraft_engine::Session::new();
    let stores = LibraryStores { dir: "unplugged".into(), catalog: Box::new(store.clone()), files: Box::new(MemStore::new()), on_disk: false };
    s.open_library_in(stores, false).unwrap();
    let app = LightcraftApp::new(s, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.step();
    let running = h.app.session.activity.start("export", "Exporting", lightcraft_engine::activity::Cancel::Yes);
    store.unplug();
    assert_eq!(h.request("engine.execute", json!({"command": "album.create", "params": {"name": "Kept"}}), T)["ok"], false);
    // (held by the launch list over this library, so nothing imports them while the test looks)
    let files = vec!["waiting.jpg".to_string()];
    let over = Some(h.app.session.library_generation());
    let chooser = Some(crate::panels::library_problem::Chooser { libraries: Vec::new(), selected: None, touched: false, asked: true, over });
    let problem = crate::panels::library_problem::LibraryProblem { chooser, pending_import: files.clone(), ..Default::default() };
    h.app.library_problem = Some(problem);
    assert!(!crate::panels::notices::may_close(&mut h.app));
    h.step();
    click(&mut h, "button:quitAnyway");
    assert!(running.is_cancelled());
    let pending = |h: &Headless| h.app.library_problem.as_ref().map(|p| p.pending_import.clone());
    assert!(matches!(h.app.quit_prompt, Some(crate::QuitPrompt::Unsaved(_))), "{:?}", h.app.quit_prompt);
    assert_eq!(pending(&h), Some(Vec::new()), "given up while the quit goes on");
    assert!(crate::panels::settings::can_switch_library(&h.app).is_ok(), "the library chosen in the launch list takes them");
    click(&mut h, "button:quitCancel");
    assert!(h.app.quit_prompt.is_none() && !h.quit_requested());
    assert_eq!(pending(&h), Some(files));
}

/// Two libraries opened one right after the other, before a frame is drawn: the photos that waited in the launch list are
/// the first one's, so the second is refused, also while a quit holds them (review of #6964).
#[test]
fn photos_waiting_in_the_launch_list_stay_with_the_first_library_opened() {
    use crate::panels::library_problem::LibraryProblem;
    let dir = tempfile::tempdir().unwrap();
    let [first, second] = ["First", "Second"].map(|name| dir.path().join(name));
    let photo = dir.path().join("waiting.png");
    let image = lightcraft_raster::Rgba8::from_fn(8, 8, |_, _| [90, 120, 150, 255]);
    std::fs::write(&photo, lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&image), &Default::default()).unwrap()).unwrap();
    for quitting in [false, true] {
        let _ = (std::fs::remove_dir_all(&first), std::fs::remove_dir_all(&second));
        let app = LightcraftApp::new(lightcraft_engine::Session::new().with_fs(), Services { png: None, ..Default::default() });
        let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
        let pending_import = vec![photo.to_string_lossy().into_owned()];
        h.app.library_problem = Some(LibraryProblem { pending_import, ..LibraryProblem::choose_later(&h.app.ui.settings) });
        h.step();
        if quitting {
            // Quit Anyway over running tasks, and then the question about unsaved changes
            crate::panels::notices::GivenUp::take(&mut h.app);
            h.app.quit_prompt = Some(crate::QuitPrompt::Unsaved("Test".into()));
        }
        let [a, b] = [&first, &second].map(|lib| h.app.run("app.openLibrary", json!({"path": lib.to_string_lossy()})));
        assert!(a.is_ok(), "{a:?}");
        assert!(b.as_ref().is_err_and(|e| e.contains("waiting to be imported")), "{b:?}");
        if quitting {
            click(&mut h, "button:quitCancel");
        }
        let deadline = std::time::Instant::now() + T;
        while h.app.session.catalog.is_empty() {
            assert!(std::time::Instant::now() < deadline, "the photo is imported");
            h.step();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(h.app.session.library.as_ref().map(|l| l.dir.clone()), Some(first.clone()));
        assert!(!second.exists() && h.app.library_problem.is_none());
    }
}

/// "Try Saving Again" can recreate the identical unsaved prompt. It is still a new prompt: its
/// first frame is shielded and focus goes back to the safe Cancel, never the Retry button that was
/// just used.
#[test]
fn retrying_an_unsaved_prompt_resets_focus_to_safe_cancel() {
    let store = Unplugged::default();
    let mut s = lightcraft_engine::Session::new();
    let stores = LibraryStores { dir: "unplugged".into(), catalog: Box::new(store.clone()), files: Box::new(MemStore::new()), on_disk: false };
    s.open_library_in(stores, false).unwrap();
    let app = LightcraftApp::new(s, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.step();
    store.unplug();
    let r = h.request("engine.execute", json!({"command": "album.create", "params": {"name": "Kept"}}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert!(!crate::panels::notices::may_close(&mut h.app), "retried, still failing: ask");
    h.step();
    h.step();
    let focused = |h: &Headless| h.view.ctx.memory(|m| m.focused());
    let cancel = h.app.widget_hits.iter().rev().find(|(w, _)| w == "button:quitCancel").map(|(_, hit)| hit.id).expect("Cancel has a real response");
    let retry = h.app.widget_hits.iter().rev().find(|(w, _)| w == "button:quitRetry").map(|(_, hit)| hit.id).expect("Retry has a real response");
    assert_eq!(focused(&h), Some(cancel), "the safe Cancel starts focused");
    assert_eq!(h.request("ui.key", json!({"key": "Tab"}), T)["ok"], true);
    assert_eq!(focused(&h), Some(retry), "Tab moved focus to Retry");
    // Activate Retry; the drive is still unplugged, so the same prompt is recreated.
    assert_eq!(h.request("ui.key", json!({"key": "Space"}), T)["ok"], true);
    h.step();
    h.step();
    assert!(matches!(h.app.quit_prompt, Some(crate::QuitPrompt::Unsaved(_))), "the retried save still asks");
    let cancel_after =
        h.app.widget_hits.iter().rev().find(|(w, _)| w == "button:quitCancel").map(|(_, hit)| hit.id).expect("the new Cancel has a real response");
    let retry_after =
        h.app.widget_hits.iter().rev().find(|(w, _)| w == "button:quitRetry").map(|(_, hit)| hit.id).expect("the new Retry has a real response");
    assert_ne!(cancel_after, retry_after);
    assert_eq!(focused(&h), Some(cancel_after), "the recreated prompt reset focus to safe Cancel");
    assert!(!h.app.quit_confirmed, "nothing quit");
}

#[test]
fn damaged_settings_file_is_shown() {
    let files = MemStore::new();
    files.set("presets.json", b"{\"user\": [ {\"id\": ".to_vec());
    let mut s = lightcraft_engine::Session::new();
    let stores = LibraryStores { dir: "lib".into(), catalog: Box::new(MemStore::new()), files: Box::new(files.clone()), on_disk: false };
    s.open_library_in(stores, false).unwrap();
    let app = LightcraftApp::new(s, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.step();
    h.step();
    assert_eq!(h.app.notices.len(), 1);
    assert!(h.app.notices[0].text.contains("presets.json is damaged"), "{:?}", h.app.notices);
    assert!(has(&h, "button:noticeOk"));
    assert!(files.files.lock().unwrap().keys().any(|k| k.starts_with("presets.json.corrupt-")));
    click(&mut h, "button:noticeOk");
    assert!(h.app.notices.is_empty(), "{:?}", h.app.notices);
    h.step();
    assert!(!has(&h, "button:noticeOk"));
}

#[test]
fn retiring_an_unwritable_sidecar_queue_never_announces_a_successful_retry() {
    let files = crate::tests_fixtures::SyntheticLibrary::new("switch-xmp");
    let photo = &files.paths()[0];
    let dir = photo.parent().unwrap();
    let mut s = lightcraft_engine::Session::new().with_fs();
    s.open_library(dir.join("first"), false).unwrap();
    s.execute("library.import", &json!({"paths": [photo]})).unwrap();
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    std::fs::create_dir(photo.with_extension("xmp")).unwrap();
    s.execute("photo.rate", &json!({"rating": 4})).unwrap();
    let app = LightcraftApp::new(s, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.view.ctx.enable_accesskit();
    h.step();
    assert!(h.app.session.unsaved_sidecars() > 0);
    h.app.ui.toast = None;
    let opened = h.request("engine.execute", json!({"command": "app.openLibrary", "params": {"path": dir.join("second")}}), T);
    assert_eq!(opened["ok"], true, "{opened}");
    h.step();
    h.step();
    assert!(h.app.notices[0].text.contains("previous library"));
    assert!(!h.app.ui.toast.as_ref().is_some_and(|t| t.0.contains("Wrote the XMP sidecars")), "{:?}", h.app.ui.toast);
    let ok = crate::control::widget_hit(&h.app, "button:noticeOk").unwrap().id.accesskit_id();
    let tree = h.view.accesskit.as_ref().expect("accessibility tree");
    assert_eq!(tree.focus, ok);
    assert_eq!(h.request("ui.key", json!({"key": "Enter"}), T)["ok"], true);
    h.step();
    assert!(h.app.notices.is_empty());
}

/// A change the catalog log's thread accepted but hadn't written yet (a drive that takes a moment,
/// then fails) is not taken for saved: the quit check waits for the thread, finds the failure and
/// saves everything with the closing snapshot before the window may close (review of #3557). It
/// used to read only the failure the thread had already reported, and close with the change in
/// no file.
#[test]
fn quitting_waits_for_what_the_log_thread_has_not_written_yet() {
    use lightcraft_catalog::fault::{self, Step};
    let dir = std::env::temp_dir().join(format!("lc-ui-quit-log-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut s = lightcraft_engine::Session::new();
    s.open_library(&dir, true).unwrap();
    let id = s.catalog.photos().map(|p| p.id).min().unwrap();
    fault::install(
        &dir,
        Arc::new(|step| {
            if step == Step::Write {
                std::thread::sleep(Duration::from_millis(400));
                return Err(std::io::Error::other("the drive is gone (test)"));
            }
            Ok(())
        }),
    );
    let app = LightcraftApp::new(s, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let r = h.request("engine.execute", json!({"command": "photo.flag", "params": {"flag": "reject", "ids": [id.0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let closes = crate::panels::notices::may_close(&mut h.app);
    let prompt = h.app.quit_prompt.as_ref().map(|p| p.text().to_string());
    // the files alone, as the next start reads them, hold the change
    let copy = dir.with_extension("copy");
    let _ = std::fs::remove_dir_all(&copy);
    std::fs::create_dir_all(&copy).unwrap();
    for f in [lightcraft_catalog::journal::SNAPSHOT, lightcraft_catalog::journal::LOG] {
        if dir.join(f).exists() {
            std::fs::copy(dir.join(f), copy.join(f)).unwrap();
        }
    }
    let (_, c, _) = lightcraft_catalog::Journal::open(Box::new(lightcraft_catalog::store::FsStore::open(&copy).unwrap())).unwrap();
    let saved = c.photo(id).map(|p| p.flag);
    fault::remove(&dir);
    drop(h);
    let _ = std::fs::remove_dir_all(&copy);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!closes || saved == Some(lightcraft_catalog::Flag::Reject), "closed with the flag in no file: {saved:?}");
    assert!(closes, "the closing snapshot saved it, so the window may close: {:?} {saved:?}", prompt);
}

/// A key pressed in a pass, as the window's input gives it.
fn key_press(key: egui::Key, modifiers: egui::Modifiers) -> egui::RawInput {
    egui::RawInput { events: vec![egui::Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers }], ..Default::default() }
}

/// #6901: a window closing on a lost GPU device runs nothing, but a quit asked for in its passes
/// is read by the app's own rules: the person's key for Quit (as bound now, not a key the native
/// menu bar takes) and Quit over the control channel, as a method or as the command. Every request
/// is answered; nothing else is run. No quit asked: none found.
#[test]
fn a_closing_window_reads_only_a_quit() {
    use egui::{Key, Modifiers};
    // (case, keymap entry for Quit, keys owned by the native menu, input, control request, quit)
    type Case = (&'static str, Option<&'static str>, bool, fn() -> egui::RawInput, Option<(&'static str, serde_json::Value)>, bool);
    let cases: Vec<Case> = vec![
        ("nothing", None, false, egui::RawInput::default, None, false),
        ("Quit's key", None, false, || key_press(Key::Q, Modifiers::COMMAND), None, true),
        ("another key", None, false, || key_press(Key::G, Modifiers::NONE), None, false),
        ("Quit's key, rebound away", Some("Cmd+Shift+E"), false, || key_press(Key::Q, Modifiers::COMMAND), None, false),
        ("the key Quit was rebound to", Some("Cmd+Shift+E"), false, || key_press(Key::E, Modifiers::COMMAND | Modifiers::SHIFT), None, true),
        ("Quit's key, the native menu's", None, true, || key_press(Key::Q, Modifiers::COMMAND), None, false),
        ("control app.quit", None, false, egui::RawInput::default, Some(("app.quit", json!({}))), true),
        ("control command", None, false, egui::RawInput::default, Some(("engine.execute", json!({"command": "app.quit"}))), true),
        ("control menu item", None, false, egui::RawInput::default, Some(("ui.menu.invoke", json!({"id": "app.quit"}))), true),
        ("control other", None, false, egui::RawInput::default, Some(("engine.execute", json!({"command": "view.gridToggle"}))), false),
    ];
    for (case, binding, native, input, request, quit) in cases {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), Services::default()).with_control(rx);
        app.ui.view = crate::state::ViewMode::Detail;
        if let Some(binding) = binding {
            app.ui.settings.keymap.insert("app.quit".into(), binding.into());
        }
        if native {
            app.native_shortcuts.insert("Cmd+Q".into());
        }
        let reply = request.map(|(method, params)| {
            let (req, reply) = crate::control::ControlRequest::new(method, params);
            tx.send(req).unwrap();
            reply
        });
        let ctx = egui::Context::default();
        let mut found = false;
        ctx.run_ui(input(), |ui| found = app.quit_asked_while_closing(ui.ctx())).drop_without_applying_deltas();
        assert_eq!(found, quit, "{case}");
        if let Some(reply) = reply {
            let reply = reply.try_recv().unwrap_or_else(|_| panic!("{case}: answered in the pass"));
            assert_eq!(reply["ok"], quit, "{case}: {reply}");
        }
        assert_eq!(app.ui.view, crate::state::ViewMode::Detail, "{case}: nothing else is run");
        assert!(!app.ui.quit && !app.quitting(), "{case}: the window carries out nothing; the host records it");
        // read once: the next pass brings nothing new
        let mut again = true;
        ctx.run_ui(egui::RawInput::default(), |ui| again = app.quit_asked_while_closing(ui.ctx())).drop_without_applying_deltas();
        assert!(!again, "{case}: taken");
    }
}

/// #6901: Quit over the control channel is under way from the pass that runs it, as Quit from the
/// window is: a host that loses the window before the close is answered still sees it.
#[test]
fn a_control_quit_is_under_way_from_the_pass_that_runs_it() {
    for method in ["app.quit", "engine.execute"] {
        let mut h = Headless::new(LightcraftApp::new(lightcraft_engine::Session::new(), Services::default()), [1200.0, 800.0], 1.0);
        h.step();
        let reply = h.send(method, json!({"command": "app.quit"})).unwrap();
        // one pass of the window's own (the host has not answered the close)
        let ctx = h.view.ctx.clone();
        ctx.run_ui(egui::RawInput::default(), |ui| {
            h.app.logic(ui.ctx());
            h.app.ui(ui);
        })
        .drop_without_applying_deltas();
        assert_eq!(reply.try_recv().unwrap()["ok"], true, "{method}");
        assert!(h.app.quitting(), "{method}: run, the close not answered yet");
    }
}
