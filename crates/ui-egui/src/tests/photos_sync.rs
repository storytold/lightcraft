//! Apple Photos sync in the app: the mark a photo wears, the menu items, the Settings section and what a finished run
//! says. The Photos library is a stand-in.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lightcraft_catalog::PhotoId;
use lightcraft_engine::photos_sync::{Access, Library, PhotosError, Replacement};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::menus::menubar::{MenuNode, menu_bar};
use crate::thumb::PhotosMark;
use crate::{LightcraftApp, Services};

pub(super) const T: Duration = Duration::from_secs(60);

/// A Photos library that takes every picture, except the one of the file name in `refuse`.
#[derive(Default)]
pub(super) struct Photos {
    pictures: Mutex<Vec<String>>,
    pub(super) refuse: Mutex<Option<String>>,
}

impl Library for Photos {
    fn takes_heic(&self) -> bool {
        true
    }
    fn access(&self, _: bool) -> Result<Access, PhotosError> {
        Ok(Access::Allowed)
    }
    fn present(&self, ids: &[String]) -> Result<Vec<bool>, PhotosError> {
        Ok(vec![true; ids.len()])
    }
    fn album(&self, _: Option<&str>, _: &str) -> Result<String, PhotosError> {
        Ok("album".into())
    }
    fn add(&self, file: &Path, _: Option<&str>) -> Result<String, PhotosError> {
        let name = file.file_name().unwrap().to_string_lossy().into_owned();
        if self.refuse.lock().unwrap().as_deref() == Some(name.as_str()) {
            return Err(PhotosError::Photos("the picture could not be read".into()));
        }
        let mut pictures = self.pictures.lock().unwrap();
        pictures.push(name);
        Ok(format!("picture-{}", pictures.len()))
    }
    fn replace(&self, _: &[Replacement]) -> Result<(), PhotosError> {
        Ok(())
    }
    fn delete(&self, _: &[String]) -> Result<(), PhotosError> {
        Ok(())
    }
}

pub(super) struct TempFolder(pub(super) std::path::PathBuf);

impl Drop for TempFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The app on a library on disk with the demo photos; with `photos`, a Photos library to sync with.
pub(super) fn app(tag: &str, photos: Option<Arc<Photos>>) -> (Headless, TempFolder) {
    let dir = TempFolder(std::env::temp_dir().join(format!("lc-ui-photos-sync-{tag}-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&dir.0);
    let mut session = lightcraft_engine::Session::new();
    session.photos_library = photos.map(|p| p as Arc<dyn Library>);
    session.open_library(&dir.0, true).unwrap();
    let mut h = Headless::new(LightcraftApp::new(session, Services::default()), [1400.0, 900.0], 1.0);
    h.settle(T);
    (h, dir)
}

fn rect(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r)
}

fn find<'a>(nodes: &'a [MenuNode], id: &str) -> Option<&'a MenuNode> {
    nodes.iter().find_map(|n| match n {
        MenuNode::Item { id: i, .. } if i == id => Some(n),
        MenuNode::Submenu { children, .. } => find(children, id),
        _ => None,
    })
}

fn in_menus(h: &Headless, id: &str) -> bool {
    menu_bar(&h.app).iter().any(|(_, items)| find(items, id).is_some())
}

/// Keep `ids` in Apple Photos and let the run end.
pub(super) fn keep(h: &mut Headless, ids: &[PhotoId]) {
    let ids: Vec<u64> = ids.iter().map(|id| id.0).collect();
    h.app.run("applePhotos.keep", json!({"ids": ids})).unwrap();
    assert!(h.step_until(T, |h| !lightcraft_engine::photos_sync::running(&h.app.session)), "the run never ended");
    h.step();
}

/// A photo with a copy wears the mark on its thumbnail, inside the picture; an edit turns the mark into the waiting
/// one; a photo outside the sync wears none.
#[test]
fn a_photo_with_a_copy_wears_the_mark() {
    let (mut h, _dir) = app("mark", Some(Arc::default()));
    let shown = h.app.session.visible_cloned();
    let (a, b) = (shown[0], shown[1]);
    h.app.ui.view = crate::state::ViewMode::PhotoGrid;
    keep(&mut h, &[a]);
    h.settle(T);
    assert_eq!((crate::photos_sync::mark(&mut h.app, a), crate::photos_sync::mark(&mut h.app, b)), (PhotosMark::Current, PhotosMark::None));
    let (mark, thumb) = (rect(&h, &format!("badge:photos:{}", a.0)).expect("the mark"), rect(&h, &format!("thumb:{}", a.0)).unwrap());
    assert!(thumb.contains_rect(mark), "the mark {mark:?} is on the photo {thumb:?}");
    assert!(rect(&h, &format!("badge:photos:{}", b.0)).is_none());
    // a screen reader finds the mark by what it says, not by its shape or colour
    h.view.ctx.enable_accesskit();
    h.step();
    h.step();
    let tree = h.view.accesskit.as_ref().expect("AccessKit is on");
    // (a text node says its text as its value)
    let said = tree.nodes.iter().filter_map(|(_, n)| n.label().or(n.value())).filter(|text| text.contains("In Apple Photos, up to date")).count();
    assert_eq!(said, 1, "one photo says it is in Apple Photos");

    h.app.run("library.select", json!({"ids": [a.0]})).unwrap();
    h.app.run("develop.set", json!({"control": "light.exposure", "value": 0.8})).unwrap();
    h.step();
    assert_eq!(crate::photos_sync::mark(&mut h.app, a), PhotosMark::Pending);
    assert!(crate::photos_sync::tip(&h.app, a, PhotosMark::Pending).is_some_and(|tip| tip.contains("edited since")));
}

/// A photo Photos would not take wears the failed mark, which says why; the run's end is an error to read.
#[test]
fn a_photo_that_could_not_be_sent_says_why() {
    let photos = Arc::new(Photos::default());
    let (mut h, _dir) = app("failed", Some(photos.clone()));
    let a = h.app.session.visible_cloned()[0];
    let name = h.app.session.catalog.photo(a).unwrap().file_name.clone();
    // (the copy is a JPEG named after the photo)
    let sent = std::path::Path::new(&name).with_extension("jpg").to_string_lossy().into_owned();
    *photos.refuse.lock().unwrap() = Some(sent);
    keep(&mut h, &[a]);
    assert_eq!(crate::photos_sync::mark(&mut h.app, a), PhotosMark::Failed);
    let tip = crate::photos_sync::tip(&h.app, a, PhotosMark::Failed).unwrap();
    assert!(tip.contains("could not be read"), "{tip}");
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert!(toast.contains("could not be read"), "the toast: {toast:?}");
}

/// The menu items are there with a Photos library and left out without one, as on Windows and Linux.
#[test]
fn the_menus_offer_the_sync_only_with_a_photos_library() {
    let (h, _dir) = app("menu", Some(Arc::default()));
    for id in ["applePhotos.sync", "applePhotos.keep", "applePhotos.remove"] {
        assert!(in_menus(&h, id), "{id}");
    }
    let (h, _dir) = app("menu-none", None);
    for id in ["applePhotos.sync", "applePhotos.keep", "applePhotos.remove"] {
        assert!(!in_menus(&h, id), "{id}");
    }
}

/// Settings → Integrations has the section with a Photos library; its choices save with the library.
#[test]
fn the_settings_section_saves_its_choices() {
    let (mut h, _dir) = app("settings", Some(Arc::default()));
    let open = |h: &mut Headless| {
        let r = h.request("engine.execute", json!({"command": "app.settings", "params": {"tab": "integrations"}}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(T);
        for _ in 0..4 {
            h.step();
        }
    };
    open(&mut h);
    assert!(rect(&h, "heading:Apple Photos").is_some());
    let r = h.request("ui.clickWidget", json!({"id": "button:applePhotosAdd-1"}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..4 {
        h.step();
    }
    let settings = h.app.session.execute("applePhotos.settings", &json!({})).unwrap();
    assert_eq!(settings["add"], "edited", "{settings}");
    let saved: Value = serde_json::from_slice(&std::fs::read(_dir.0.join("prefs.json")).unwrap()).unwrap();
    assert_eq!(saved["applePhotosSync"]["add"], "edited", "{saved}");

    let (mut h, _dir) = app("settings-none", None);
    open(&mut h);
    assert!(rect(&h, "heading:Apple Photos").is_none(), "no section without a Photos library");
}

/// What a finished run says: the counts of a run the user started, nothing for an automatic one that went well, and
/// an error to read when photos failed or the run was stopped.
#[test]
fn a_finished_run_says_what_it_did() {
    let run = |added: u64, failed: u64, automatic: bool| json!({"added": added, "updated": 0, "removed": 0, "failed": failed, "automatic": automatic, "firstError": "no room"});
    let (text, error) = crate::photos_sync::outcome(&run(3, 0, false)).unwrap();
    assert!(text.contains('3') && !error, "{text}");
    assert_eq!(crate::photos_sync::outcome(&run(3, 0, true)), None, "an automatic run that went well says nothing");
    let (text, error) = crate::photos_sync::outcome(&run(1, 2, true)).unwrap();
    assert!(text.contains("no room") && error, "{text}");
    // a sync that was asked for and found nothing to do says so; one that started by itself stays silent
    let nothing = |automatic: bool| json!({"total": 0, "added": 0, "updated": 0, "removed": 0, "failed": 0, "automatic": automatic});
    assert!(crate::photos_sync::outcome(&nothing(false)).is_some_and(|(text, error)| text.contains("up to date") && !error));
    assert_eq!(crate::photos_sync::outcome(&nothing(true)), None);
    let stopped = json!({"stopped": "LightCraft isn't allowed to use your Photos library."});
    assert!(crate::photos_sync::outcome(&stopped).is_some_and(|(text, error)| text.contains("allowed") && error));
}

/// A clock the test moves, in seconds past ten o'clock, well after the library was opened.
fn clock(h: &mut Headless) -> Arc<AtomicU64> {
    let now = Arc::new(AtomicU64::new(0));
    let read = now.clone();
    h.app.session.clock = Box::new(move || {
        let s = read.load(Ordering::Relaxed);
        format!("2999-01-01T10:{:02}:{:02}", s / 60, s % 60)
    });
    now
}

/// The app tells the sync which photo is on screen: an edited one waits while it is, and is sent on the way back to
/// the grid.
#[test]
fn going_back_to_the_grid_sends_the_edited_photo() {
    let (mut h, _dir) = app("leave", Some(Arc::default()));
    let now = clock(&mut h);
    let a = h.app.session.visible_cloned()[0];
    keep(&mut h, &[a]);
    h.app.run("library.select", json!({"ids": [a.0]})).unwrap();
    h.app.ui.view = crate::state::ViewMode::Detail;
    // (the Edit panel stays out in the grid: going back still leaves the photo)
    h.app.ui.right = crate::state::RightPanel::Edit;
    h.settle(T);
    h.app.run("develop.set", json!({"control": "light.exposure", "value": 0.8})).unwrap();
    h.step();
    now.fetch_add(30, Ordering::Relaxed);
    // (long enough for the sync's next look)
    std::thread::sleep(lightcraft_engine::photos_sync::AUTO_EVERY);
    // (a run shows as running in the frame that starts it)
    for _ in 0..60 {
        h.step();
        assert!(!lightcraft_engine::photos_sync::running(&h.app.session), "sent while still on screen");
    }
    assert_eq!(crate::photos_sync::mark(&mut h.app, a), PhotosMark::Pending);
    h.app.ui.view = crate::state::ViewMode::PhotoGrid;
    let started = std::time::Instant::now();
    while crate::photos_sync::mark(&mut h.app, a) != PhotosMark::Current {
        assert!(started.elapsed() < T, "not sent on leaving");
        h.step();
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Quitting while a sync runs by itself asks nothing.
#[test]
fn an_automatic_sync_does_not_hold_up_quitting() {
    let (mut h, _dir) = app("quit", Some(Arc::default()));
    h.app.session.execute("applePhotos.settings", &json!({"add": "picked"})).unwrap();
    // (the run that is allowed: a first sync, by hand)
    h.app.session.execute("applePhotos.sync", &json!({"wait": true})).unwrap();
    let a = h.app.session.visible_cloned()[0];
    h.app.session.execute("photo.flag", &json!({"ids": [a.0], "flag": "none"})).unwrap();
    h.app.session.execute("photo.flag", &json!({"ids": [a.0], "flag": "pick"})).unwrap();
    std::thread::sleep(lightcraft_engine::photos_sync::AUTO_EVERY);
    let v = h.app.session.execute("applePhotos.pump", &json!({})).unwrap();
    assert_eq!(v["active"], true, "{v}");
    let ctx = h.view.ctx.clone();
    assert!(h.app.may_close_after_saving_edits(&ctx), "quitting waits: {:?}", h.app.quit_prompt.as_ref().map(crate::QuitPrompt::text));
}
