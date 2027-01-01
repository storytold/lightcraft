//! Move Files to Trash… in the app (see `lightcraft_engine::trash`): the one way out of the
//! library that takes a photo's file along, and it always asks first.
//!
//! The tests use a Trash of their own (a folder in a scratch directory).
//!
//! Scenarios:
//! - Given a photo selected, when Photo ▸ Move Files to Trash… is chosen, then a question says
//!   what will happen and nothing has happened yet; Cancel leaves photo and file; OK takes the
//!   photo out of the library and its file to the Trash, and says so; Undo brings both back.
//! - The same from a photo's menu in the grid, for a photo in the library and for one in
//!   Recently Deleted; from Recently Deleted all of them can go at once.
//! - With "Confirm before moving photos to Recently Deleted" on, the Delete question offers Move Files to Trash… as a
//!   second answer, which leads to the same question.
//! - Given photos on a disk without a Trash, then after the other files have moved, a second
//!   question asks whether theirs may be erased for good; Cancel there leaves them in the library
//!   with their files; OK erases them.
//! - A file that can't be moved stays with its photo, and a notice says why.
//! - Delete itself, with or without its question, still moves photos to Recently Deleted and
//!   touches no file.
//! - The question closes at once and the files move in the background, under a row whose ✕
//!   stops the work after the file in hand; a second Move Files to Trash waits for the first;
//!   quitting waits for the file in hand and keeps what moved.
//! - Undo and Redo of such a step move their files in the background too.

// (a Unix feature: Move Files to Trash… is not available on Windows or in the browser yet)
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use lightcraft_engine::trash::{Bin, BinError, TrashHere};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::panels::trash_files::TrashAsk;
use crate::state::Dialog;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// A scratch folder that goes away with the test, however it ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("lc-ui-trash-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        Scratch(dir)
    }
    fn file(&self, rel: &str) -> String {
        let p = self.0.join("photos").join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "x").unwrap();
        p.to_string_lossy().to_string()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Holds back files moved through a `slow` folder until it is opened, counting them as they come.
#[derive(Default)]
struct Gate {
    /// (open, how many arrived)
    state: Mutex<(bool, usize)>,
    changed: Condvar,
}

impl Gate {
    fn pass(&self) {
        let mut s = self.state.lock().unwrap();
        s.1 += 1;
        self.changed.notify_all();
        while !s.0 {
            s = self.changed.wait(s).unwrap();
        }
    }
    fn open(&self) {
        self.state.lock().unwrap().0 = true;
        self.changed.notify_all();
    }
    fn close(&self) {
        self.state.lock().unwrap().0 = false;
    }
    /// How many files arrived so far.
    fn arrived(&self) -> usize {
        self.state.lock().unwrap().1
    }
}

/// Releases the worker before the app is dropped, including when a test assertion fails.
struct OpenGateOnDrop(Arc<Gate>);

impl std::ops::Deref for OpenGateOnDrop {
    type Target = Gate;

    fn deref(&self) -> &Gate {
        &self.0
    }
}

impl Drop for OpenGateOnDrop {
    fn drop(&mut self) {
        self.open();
    }
}

/// Run frames until `n` files arrived at `gate` (the work starts from a frame, once the disks
/// were surveyed). `false`: not within `T`.
fn wait_arrived(h: &mut Headless, gate: &Gate, n: usize) -> bool {
    h.step_until(T, |_| gate.arrived() >= n)
}

/// Whether `path` has a part named `part` (a folder of that name on the way).
fn under(path: &Path, part: &str) -> bool {
    path.components().any(|c| c.as_os_str() == part)
}

/// A Trash that is a folder. Paths through a `nas` folder are on a disk without a Trash (which
/// the disk says before anything moves), through a `far` folder on one that says so only when a
/// file is tried (as on Linux); paths through a `stuck` folder or naming a `stuck` file can't be
/// moved; paths through a `slow` folder wait at its [`Gate`], and so do files put back into a
/// `held` folder.
struct FolderBin {
    dir: PathBuf,
    next: Mutex<u32>,
    gate: Arc<Gate>,
}

impl Bin for FolderBin {
    fn trash(&self, path: &Path) -> Result<Option<PathBuf>, BinError> {
        if under(path, "nas") || under(path, "far") {
            return Err(BinError::NoTrash);
        }
        if path.file_stem().is_some_and(|s| s == "stuck") || under(path, "stuck") {
            return Err(BinError::Failed("the file is in use".into()));
        }
        if under(path, "slow") {
            self.gate.pass();
        }
        let mut n = self.next.lock().unwrap();
        *n += 1;
        let to = self.dir.join(format!("{}-{}", *n, path.file_name().unwrap().to_string_lossy()));
        std::fs::rename(path, &to).map_err(|e| BinError::Failed(e.to_string()))?;
        Ok(Some(to))
    }

    fn put_back(&self, at: &Path, to: &Path) -> std::io::Result<()> {
        if under(to, "held") {
            self.gate.pass();
        }
        std::fs::rename(at, to)
    }

    fn trash_here(&self, folder: &Path) -> TrashHere {
        if under(folder, "nas") { TrashHere::No } else { TrashHere::Unknown }
    }
}

/// The app showing a library of the files `rel` (made in `dir`), the first one selected.
fn app(dir: &Scratch, rel: &[&str]) -> (Headless, Vec<u64>, Vec<String>) {
    let (h, ids, paths, gate) = app_gated(dir, rel);
    gate.open();
    (h, ids, paths)
}

/// [`app`], with the gate files in a `slow` folder wait at, closed.
fn app_gated(dir: &Scratch, rel: &[&str]) -> (Headless, Vec<u64>, Vec<String>, OpenGateOnDrop) {
    app_in(lightcraft_engine::Session::new(), dir, rel)
}

fn app_in(mut session: lightcraft_engine::Session, dir: &Scratch, rel: &[&str]) -> (Headless, Vec<u64>, Vec<String>, OpenGateOnDrop) {
    let gate = Arc::new(Gate::default());
    session.trash = Arc::new(FolderBin { dir: dir.0.join("bin"), next: Mutex::new(0), gate: gate.clone() });
    let (mut ids, mut paths) = (Vec::new(), Vec::new());
    for r in rel {
        let path = dir.file(r);
        let id = session.catalog.alloc_photo_id();
        let name = Path::new(&path).file_name().unwrap().to_string_lossy().to_string();
        let p = Photo::new(id, Source::File { path: path.clone() }, &name, "JPEG", 60, 40, "2026-01-01T10:00:00");
        session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        ids.push(id.0);
        paths.push(path);
    }
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    ask(&mut h, "ui.set", json!({"view": "photoGrid"}));
    run(&mut h, "library.select", json!({"ids": [ids[0]]}));
    (h, ids, paths, OpenGateOnDrop(gate))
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

fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

fn click(h: &mut Headless, id: &str) {
    ask(h, "ui.clickWidget", json!({"id": id}));
}

fn in_library(h: &Headless, id: u64) -> bool {
    h.app.session.catalog.photo(PhotoId(id)).is_some()
}

fn exists(path: &str) -> bool {
    Path::new(path).exists()
}

/// Let the Erase question's button become available (by the app's own clock).
fn wait_for_erase(h: &mut Headless) {
    let Some(Dialog::TrashFiles(TrashAsk::Erase { since, .. })) = h.app.ui.dialog.clone() else { panic!("no Erase question: {:?}", h.app.ui.dialog) };
    let ready = since + crate::panels::trash_files::ERASE_SETTLE_SECONDS + 0.05;
    assert!(h.step_until(T, |h| h.app.tick_now() >= ready), "the app's clock moves on");
    h.step();
}

fn toast(h: &Headless) -> String {
    h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default()
}

fn browse_pngs(h: &mut Headless, folder: &Path, n: u8) -> Vec<PhotoId> {
    std::fs::create_dir_all(folder).unwrap();
    let options = lightcraft_engine::export::ExportOptions { format: lightcraft_engine::export::ExportFormat::Png, ..Default::default() };
    for i in 0..n {
        let img = lightcraft_raster::Rgba8::from_fn(24, 16, |x, y| [(x * 9) as u8, (y * 12) as u8, 40 * i, 255]);
        std::fs::write(folder.join(format!("p{i}.png")), lightcraft_engine::export::encode_image(&img, &options).unwrap()).unwrap();
    }
    run(h, "library.browse", json!({"path": folder, "subfolders": false}));
    let ids = h.app.session.visible_cloned();
    assert_eq!(ids.len(), usize::from(n));
    assert!(ids.iter().all(|id| h.app.session.catalog.photo(*id).unwrap().local));
    ids
}

#[test]
fn local_delete_confirms_the_folder_selection_and_trashed_files_stay_gone_on_rebrowse() {
    let dir = Scratch::new("local-delete");
    let (mut h, outside, paths) = app(&dir, &["outside.jpg"]);
    let folder = dir.0.join("photos/local");
    let ids = browse_pngs(&mut h, &folder, 3);
    let names: Vec<_> = ids.iter().map(|id| h.app.session.catalog.photo(*id).unwrap().file_name.clone()).collect();
    let originals = names.iter().map(|name| folder.join(name)).collect::<Vec<_>>();
    // Local shows photos in the folder whether or not they were added to My Photos.
    run(&mut h, "photo.addToLibrary", json!({"ids": [ids[1].0]}));
    h.app.ui.settings.confirm_delete = false;
    h.view.ctx.enable_accesskit();
    run(&mut h, "library.select", json!({"ids": [ids[0].0, ids[1].0, outside[0]]}));
    ask(&mut h, "ui.key", json!({"key": "Delete"}));
    assert!(matches!(&h.app.ui.dialog, Some(Dialog::TrashFiles(TrashAsk::Trash { ids: asked, .. })) if *asked == [ids[0].0, ids[1].0]));
    assert!(h.step_until(T, |h| h.view.accesskit.as_ref().is_some_and(|tree| {
        tree.nodes
            .iter()
            .any(|(_, node)| node.role() == egui::accesskit::Role::Button && node.label() == Some("Move to Trash") && !node.is_disabled())
    })));
    assert!(
        h.view.accesskit.as_ref().is_some_and(|tree| tree.nodes.iter().any(|(_, node)| node.value().is_some_and(|v| v.contains("My Photos")))),
        "the question says that the added photo leaves My Photos too"
    );
    ask(&mut h, "ui.key", json!({"key": "Tab"}));
    assert!(h.step_until(T, |h| {
        let Some(cancel) = crate::control::widget_hit(&h.app, "button:dialogCancel") else { return false };
        h.view.accesskit.as_ref().is_some_and(|tree| tree.focus == cancel.id.accesskit_id())
    }));
    ask(&mut h, "ui.key", json!({"key": "Escape"}));
    assert!(h.app.ui.dialog.is_none() && h.app.trash_run.is_none());
    assert!(originals.iter().all(|path| path.exists()));
    assert!(ids.iter().all(|id| h.app.session.catalog.photo(*id).is_some_and(|p| !p.deleted)));

    run(&mut h, "library.select", json!({"ids": [ids[0].0, ids[1].0]}));
    ask(&mut h, "ui.clickWidget", json!({"id": format!("thumb:{}", ids[0].0), "button": "right"}));
    click(&mut h, "button:contextTrashFiles");
    click(&mut h, "button:dialogOk");
    assert!(toast(&h).contains("removed from My Photos: 1"), "only the added photo was in it: {}", toast(&h));
    assert!(originals[..2].iter().all(|path| !path.exists()));
    assert!(originals[2].exists() && exists(&paths[0]));
    assert_eq!(h.app.session.selected(), vec![ids[2]], "selection follows the remaining photo");
    assert!(ids[..2].iter().all(|id| h.app.session.catalog.photo(*id).is_none()), "no records remain to show in Recently Deleted");
    run(&mut h, "library.browse", json!({"path": folder, "subfolders": false}));
    assert_eq!(h.app.session.visible_cloned(), [ids[2]], "the moved originals stay out of the folder");
    run(&mut h, "edit.undo", json!({}));
    assert!(originals.iter().all(|path| path.exists()), "Undo restores the originals from Trash");
    assert!(h.app.session.catalog.photo(ids[0]).is_some_and(|p| p.local && !p.deleted));
    assert!(h.app.session.catalog.photo(ids[1]).is_some_and(|p| !p.local && !p.deleted));
}

#[test]
fn local_photo_menu_requires_separate_erase_consent_on_a_disk_without_trash() {
    let dir = Scratch::new("local-no-trash");
    let (mut h, _, _) = app(&dir, &["outside.jpg"]);
    let folder = dir.0.join("photos/nas");
    let id = browse_pngs(&mut h, &folder, 1)[0];
    let path = folder.join("p0.png");
    // The explicit commands retain their catalog meanings even with Local on screen.
    let r = h.request("engine.execute", json!({"command": "photo.trashFiles", "params": {"ids": [id.0]}}), T);
    assert_eq!(r["ok"], false, "{r}");
    run(&mut h, "photo.delete", json!({"ids": [id.0]}));
    assert!(h.app.session.catalog.photo(id).unwrap().deleted && path.exists());
    run(&mut h, "photo.restore", json!({"ids": [id.0]}));
    run(&mut h, "library.select", json!({"ids": [], "active": id.0}));

    crate::menubar::run_native_command(&mut h.app, "photo.delete", json!({}));
    h.settle(SETTLE);
    click(&mut h, "button:dialogOk");
    wait_for_erase(&mut h);
    assert!(path.exists() && in_library(&h, id.0), "the first confirmation leaves the file and record in place");
    click(&mut h, "button:dialogOk");
    assert!(!path.exists() && !in_library(&h, id.0));
}

#[test]
fn local_erase_confirmation_keeps_a_photo_relinked_outside_the_folder() {
    let dir = Scratch::new("local-relink-before-erase");
    let (mut h, _, _) = app(&dir, &["outside.jpg"]);
    let folder = dir.0.join("photos/nas");
    let ids = browse_pngs(&mut h, &folder, 2);
    let originals: Vec<_> = ids.iter().map(|id| folder.join(&h.app.session.catalog.photo(*id).unwrap().file_name)).collect();
    run(&mut h, "library.select", json!({"ids": [ids[0].0, ids[1].0]}));
    ask(&mut h, "ui.key", json!({"key": "Delete"}));
    click(&mut h, "button:dialogOk");
    wait_for_erase(&mut h);
    assert!(matches!(
        &h.app.ui.dialog,
        Some(Dialog::TrashFiles(TrashAsk::Erase { ids: asked, local_folder: true, .. }))
            if asked.len() == ids.len() && ids.iter().all(|id| asked.contains(&id.0))
    ));

    let replacement = dir.file("other/replacement.png");
    let sidecars = [dir.file("other/replacement.xmp"), dir.file("other/replacement.png.xmp")];
    let source = Source::File { path: replacement.clone() };
    h.app
        .session
        .catalog
        .apply(Op::Relink { id: ids[0], file_name: "replacement.png".into(), source: source.clone(), format: None, kind: None })
        .unwrap();
    click(&mut h, "button:dialogOk");

    assert!(originals[0].exists(), "the reported original stayed in place");
    assert!(exists(&replacement) && sidecars.iter().all(|path| exists(path)), "the replacement and its sidecars stayed in place");
    assert!(h.app.session.catalog.photo(ids[0]).is_some_and(|p| p.source == source && p.local && !p.deleted));
    assert!(!originals[1].exists() && !in_library(&h, ids[1].0), "the unchanged photo still follows the approval");
    assert!(toast(&h).contains("not erased"), "{}", toast(&h));
    assert!(h.app.ui.dialog.is_none());
}

#[test]
fn local_erase_requires_a_new_trash_question_for_an_unconfirmed_replacement() {
    for relink in [false, true] {
        let dir = Scratch::new("local-review-changed-file");
        let (mut h, _, _) = app(&dir, &["outside.jpg"]);
        let folder = dir.0.join(if relink { "photos/nas" } else { "photos/far" });
        let id = browse_pngs(&mut h, &folder, 1)[0];
        let original = folder.join("p0.png");
        run(&mut h, "library.select", json!({"ids": [id.0]}));
        ask(&mut h, "ui.key", json!({"key": "Delete"}));
        click(&mut h, "button:dialogOk");
        wait_for_erase(&mut h);

        let (current, saved) = if relink {
            let current = folder.join("relinked.png");
            std::fs::copy(&original, &current).unwrap();
            h.app
                .session
                .catalog
                .apply(Op::Relink {
                    id,
                    file_name: "relinked.png".into(),
                    source: Source::File { path: current.to_string_lossy().into_owned() },
                    format: None,
                    kind: None,
                })
                .unwrap();
            (current, original)
        } else {
            let saved = folder.join("saved.original");
            std::fs::rename(&original, &saved).unwrap();
            std::fs::copy(&saved, &original).unwrap();
            (original, saved)
        };
        click(&mut h, "button:dialogOk");
        assert!(current.exists() && saved.exists() && in_library(&h, id.0));
        assert!(h.app.ui.dialog.is_none(), "a changed file needs its own Trash decision");
        assert!(toast(&h).contains("use Delete again"), "{}", toast(&h));

        run(&mut h, "library.select", json!({"ids": [id.0]}));
        ask(&mut h, "ui.key", json!({"key": "Delete"}));
        click(&mut h, "button:dialogOk");
        wait_for_erase(&mut h);
        assert!(current.exists() && saved.exists());
        click(&mut h, "button:dialogOk");
        assert!(!current.exists() && saved.exists() && !in_library(&h, id.0));
    }
}

#[test]
fn move_files_to_trash_asks_first_and_undo_brings_photo_and_file_back() {
    let dir = Scratch::new("ask");
    let (mut h, ids, paths) = app(&dir, &["a.jpg", "b.jpg"]);
    run(&mut h, "dialog.trashFiles", json!({}));
    assert!(matches!(
        &h.app.ui.dialog,
        Some(Dialog::TrashFiles(TrashAsk::Trash { ids: asked, emptying: false, since: None, library, .. }))
            if *asked == ids[..1] && *library == h.app.session.library_generation()
    ));
    assert!(in_library(&h, ids[0]) && exists(&paths[0]), "asking does nothing");
    ask(&mut h, "ui.dialog.cancel", json!({}));
    assert!(in_library(&h, ids[0]) && exists(&paths[0]), "Cancel leaves photo and file");
    run(&mut h, "dialog.trashFiles", json!({}));
    click(&mut h, "button:dialogOk");
    assert!(!in_library(&h, ids[0]) && !exists(&paths[0]), "out of the library, the file in the Trash");
    assert!(in_library(&h, ids[1]) && exists(&paths[1]));
    assert_eq!(h.app.ui.dialog, None);
    assert!(toast(&h).contains("Trash"), "it says what it did: {:?}", toast(&h));
    run(&mut h, "edit.undo", json!({}));
    assert!(in_library(&h, ids[0]) && exists(&paths[0]), "Undo brings both back");
}

#[test]
fn relinking_while_the_trash_question_is_open_requires_a_fresh_question() {
    let dir = Scratch::new("relink");
    let (mut h, ids, paths) = app(&dir, &["original.jpg"]);
    run(&mut h, "dialog.trashFiles", json!({}));
    let replacement = dir.file("replacement.jpg");
    h.app
        .session
        .catalog
        .apply(Op::Relink {
            id: PhotoId(ids[0]),
            file_name: "replacement.jpg".into(),
            source: Source::File { path: replacement.clone() },
            format: None,
            kind: None,
        })
        .unwrap();
    click(&mut h, "button:dialogOk");
    assert!(h.app.trash_run.is_none() && h.app.ui.dialog.is_none());
    assert!(in_library(&h, ids[0]) && exists(&paths[0]) && exists(&replacement));
    assert!(toast(&h).contains("file locations changed"), "{}", toast(&h));

    run(&mut h, "dialog.trashFiles", json!({}));
    click(&mut h, "button:dialogOk");
    assert!(!in_library(&h, ids[0]) && !exists(&replacement) && exists(&paths[0]));
}

#[test]
fn a_file_replaced_while_the_trash_question_is_open_stays_and_the_others_go() {
    let dir = Scratch::new("replace-before-approval");
    let (mut h, ids, paths) = app(&dir, &["a.jpg", "b.jpg"]);
    run(&mut h, "library.select", json!({"ids": ids}));
    run(&mut h, "dialog.trashFiles", json!({}));
    let original = dir.0.join("saved-b.jpg");
    std::fs::rename(&paths[1], &original).unwrap();
    std::fs::write(&paths[1], "y").unwrap();

    click(&mut h, "button:dialogOk");
    assert!(!in_library(&h, ids[0]) && !exists(&paths[0]), "the file as it was asked about went");
    assert!(in_library(&h, ids[1]));
    assert_eq!(std::fs::read_to_string(&paths[1]).unwrap(), "y");
    assert!(toast(&h).contains("changed"), "{}", toast(&h));
}

#[test]
fn approval_waits_for_the_original_file_check() {
    let dir = Scratch::new("checking-originals");
    let (mut h, ids, paths) = app(&dir, &["a.jpg"]);
    h.view.ctx.enable_accesskit();
    run(&mut h, "dialog.trashFiles", json!({}));
    let Some(Dialog::TrashFiles(TrashAsk::Trash { check, .. })) = &mut h.app.ui.dialog else { panic!("no Trash question") };
    // Keep the dialog in its pending state without depending on worker scheduling.
    *check = Default::default();
    assert!(h.step_until(T, |h| {
        h.view.accesskit.as_ref().is_some_and(|tree| {
            tree.nodes.iter().any(|(_, node)| node.label() == Some("Move to Trash") && node.is_disabled())
                && tree.nodes.iter().any(|(_, node)| {
                    node.value().or_else(|| node.label()) == Some("Checking original files…") && node.live() == Some(egui::accesskit::Live::Polite)
                })
        })
    }));
    assert_eq!(h.request("ui.dialog.confirm", json!({}), T)["ok"], false);
    assert!(matches!(&h.app.ui.dialog, Some(Dialog::TrashFiles(TrashAsk::Trash { .. }))));
    ask(&mut h, "ui.dialog.cancel", json!({}));
    assert!(h.app.trash_run.is_none() && in_library(&h, ids[0]) && exists(&paths[0]));
}

#[test]
fn a_question_left_open_while_another_library_opens_trashes_and_erases_nothing() {
    for erase in [false, true] {
        let dir = Scratch::new(if erase { "other-library-erase" } else { "other-library" });
        let (mut h, ids, paths) = app(&dir, &["a.jpg", "nas/b.jpg"]);
        run(&mut h, "library.select", json!({"ids": [ids[if erase { 1 } else { 0 }]]}));
        run(&mut h, "dialog.trashFiles", json!({}));
        if erase {
            click(&mut h, "button:dialogOk");
            wait_for_erase(&mut h);
        }
        assert!(matches!(h.app.ui.dialog, Some(Dialog::TrashFiles(_))), "{:?}", h.app.ui.dialog);
        // another library opens meanwhile (the menu bar and agents reach past a dialog): the
        // numbers in the question are other photos there
        h.app.session.open_library(dir.0.join("other/lib"), false).unwrap();
        h.settle(SETTLE);
        // the question closes itself (the run that asked it, or the poll when none is behind it)
        assert!(!has(&h, "button:dialogOk"), "the question closed");
        assert!(toast(&h).contains("Another library was opened"), "{:?}", toast(&h));
        assert!(paths.iter().all(|p| exists(p)), "no file went anywhere");
        assert_eq!(h.app.ui.dialog, None);
        assert!(h.app.trash_run.is_none());
    }
}

#[test]
fn a_photo_s_menu_in_the_grid_offers_it_in_the_library_and_in_recently_deleted() {
    let dir = Scratch::new("menu");
    let (mut h, ids, paths) = app(&dir, &["a.jpg", "b.jpg", "c.jpg"]);
    ask(&mut h, "ui.clickWidget", json!({"id": format!("thumb:{}", ids[0]), "button": "right"}));
    assert!(has(&h, "button:contextTrashFiles"), "beside Delete Photo");
    click(&mut h, "button:contextTrashFiles");
    assert!(matches!(h.app.ui.dialog, Some(Dialog::TrashFiles(TrashAsk::Trash { .. }))));
    ask(&mut h, "ui.dialog.cancel", json!({}));
    // in Recently Deleted: one photo, then all that are left
    run(&mut h, "library.select", json!({"ids": [ids[0], ids[1], ids[2]]}));
    run(&mut h, "photo.delete", json!({}));
    assert!(paths.iter().all(|p| exists(p)), "Delete touches no file");
    run(&mut h, "library.source", json!({"kind": "recentlyDeleted"}));
    run(&mut h, "library.select", json!({"ids": [ids[0]]}));
    ask(&mut h, "ui.clickWidget", json!({"id": format!("thumb:{}", ids[0]), "button": "right"}));
    click(&mut h, "button:contextTrashFiles");
    click(&mut h, "button:dialogOk");
    assert!(!in_library(&h, ids[0]) && !exists(&paths[0]) && exists(&paths[1]));
    ask(&mut h, "ui.clickWidget", json!({"id": format!("thumb:{}", ids[1]), "button": "right"}));
    click(&mut h, "button:contextEmptyTrashFiles");
    assert!(matches!(
        &h.app.ui.dialog,
        Some(Dialog::TrashFiles(TrashAsk::Trash { ids: asked, emptying: true, since: None, library, .. }))
            if *asked == ids[1..] && *library == h.app.session.library_generation()
    ));
    let undo = h.app.session.undo.len();
    click(&mut h, "button:dialogOk");
    assert!(!exists(&paths[1]) && !exists(&paths[2]) && !in_library(&h, ids[2]));
    assert_eq!(h.app.session.undo.len(), undo + 1, "one step");
}

#[test]
fn moving_all_recently_deleted_files_asks_only_about_library_photos() {
    let dir = Scratch::new("recently-deleted-local");
    let (mut h, ids, _) = app(&dir, &["library.jpg"]);
    run(&mut h, "photo.delete", json!({"ids": ids}));

    let local_path = dir.file("browsed.jpg");
    let local_id = h.app.session.catalog.alloc_photo_id();
    let mut local = Photo::new(local_id, Source::File { path: local_path.clone() }, "browsed.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00");
    local.local = true;
    local.deleted = true;
    h.app.session.catalog.apply(Op::AddPhoto { photo: Box::new(local) }).unwrap();

    let params = json!({"recentlyDeleted": true});
    run(&mut h, "dialog.trashFiles", params.clone());
    assert!(matches!(
        &h.app.ui.dialog,
        Some(Dialog::TrashFiles(TrashAsk::Trash { ids: asked, emptying: true, .. })) if *asked == ids
    ));
    click(&mut h, "button:dialogOk");
    assert!(!in_library(&h, ids[0]));
    assert!(in_library(&h, local_id.0) && exists(&local_path));

    assert!(h.app.run("dialog.trashFiles", params).is_err());
    assert!(h.app.ui.dialog.is_none() && h.app.trash_run.is_none());
}

#[test]
fn the_delete_question_offers_move_files_to_trash_as_a_second_answer() {
    let dir = Scratch::new("confirm");
    let (mut h, ids, paths) = app(&dir, &["a.jpg", "b.jpg"]);
    h.app.ui.settings.confirm_delete = true;
    ask(&mut h, "ui.key", json!({"key": "delete"}));
    assert_eq!(h.app.ui.dialog, Some(Dialog::ConfirmDelete { count: 1 }));
    assert!(has(&h, "button:dialogTrashFiles"));
    click(&mut h, "button:dialogTrashFiles");
    assert!(
        matches!(&h.app.ui.dialog, Some(Dialog::TrashFiles(TrashAsk::Trash { ids: asked, since: Some(_), .. })) if *asked == vec![ids[0]]),
        "the other question: {:?}",
        h.app.ui.dialog
    );
    // a second click of a double-click does not answer it: its button waits a moment
    click(&mut h, "button:dialogOk");
    assert!(in_library(&h, ids[0]) && exists(&paths[0]), "still nothing done");
    ask(&mut h, "ui.dialog.cancel", json!({}));
    // Delete's own answer is what it was: to Recently Deleted, no file touched
    ask(&mut h, "ui.key", json!({"key": "delete"}));
    click(&mut h, "button:dialogOk");
    assert!(h.app.session.catalog.photo(PhotoId(ids[0])).unwrap().deleted && exists(&paths[0]));
    // …and without the question too
    h.app.ui.settings.confirm_delete = false;
    run(&mut h, "library.select", json!({"ids": [ids[1]]}));
    ask(&mut h, "ui.key", json!({"key": "delete"}));
    assert!(h.app.session.catalog.photo(PhotoId(ids[1])).unwrap().deleted && exists(&paths[1]));
    assert_eq!(h.app.ui.dialog, None);
}

#[test]
fn photos_on_a_disk_without_a_trash_get_a_second_question_before_anything_is_erased() {
    let dir = Scratch::new("far-disk");
    let (mut h, ids, paths) = app(&dir, &["a.jpg", "nas/b.jpg", "nas/c.jpg"]);
    run(&mut h, "library.select", json!({"ids": ids}));
    run(&mut h, "dialog.trashFiles", json!({}));
    click(&mut h, "button:dialogOk");
    assert!(
        matches!(&h.app.ui.dialog, Some(Dialog::TrashFiles(TrashAsk::Erase { ids: asked, .. })) if *asked == vec![ids[1], ids[2]]),
        "the others are asked about: {:?}",
        h.app.ui.dialog
    );
    assert!(!in_library(&h, ids[0]) && !exists(&paths[0]), "the file that can go to the Trash went");
    // a second click meant for the first question does not answer this one
    click(&mut h, "button:dialogOk");
    assert!(matches!(h.app.ui.dialog, Some(Dialog::TrashFiles(TrashAsk::Erase { .. }))), "its button waits a moment");
    assert!(in_library(&h, ids[1]) && exists(&paths[1]) && exists(&paths[2]), "nothing of them is touched yet");
    wait_for_erase(&mut h);
    click(&mut h, "button:dialogOk");
    assert!(ids.iter().all(|id| !in_library(&h, *id)) && paths.iter().all(|p| !exists(p)));
    assert_eq!(h.app.ui.dialog, None);
    assert!(toast(&h).to_lowercase().contains("erased"), "{:?}", toast(&h));
    // undo of the erase, then of the move: the file in the Trash comes back, the erased ones don't
    run(&mut h, "edit.undo", json!({}));
    run(&mut h, "edit.undo", json!({}));
    assert!(ids.iter().all(|id| in_library(&h, *id)) && exists(&paths[0]) && !exists(&paths[1]));
}

/// The rows in the activity stack (`activity.list`).
fn rows(h: &mut Headless) -> Vec<Value> {
    let r = h.request("engine.execute", json!({"command": "activity.list", "params": {}}), T);
    r["result"]["tasks"].as_array().cloned().unwrap_or_default()
}

/// Answer the question with OK without waiting for the work: the click is queued input, so
/// frames run until the run has started.
fn confirm_and_go(h: &mut Headless) {
    let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(T, |h| h.app.trash_run.is_some()), "the work starts: {:?}", h.app.ui.dialog);
}

#[test]
fn the_question_closes_at_once_and_the_files_move_in_the_background() {
    let dir = Scratch::new("background");
    let (mut h, ids, paths, gate) = app_gated(&dir, &["slow/a.jpg", "slow/b.jpg"]);
    run(&mut h, "library.select", json!({"ids": ids}));
    run(&mut h, "dialog.trashFiles", json!({}));
    confirm_and_go(&mut h);
    assert_eq!(h.app.ui.dialog, None, "the question closed with the click");
    let listed = rows(&mut h);
    assert!(listed.iter().any(|r| r["kind"] == "trash" && r["cancellable"] == true), "{listed:?}");
    assert!(ids.iter().all(|id| in_library(&h, *id)), "the photos leave when their files have moved");
    gate.open();
    assert!(h.step_until(SETTLE, |h| h.app.trash_run.is_none()), "the work ends");
    assert!(paths.iter().all(|p| !exists(p)) && ids.iter().all(|id| !in_library(&h, *id)));
    assert!(toast(&h).contains("Files moved to the Trash"), "{:?}", toast(&h));
    assert!(rows(&mut h).is_empty(), "the row goes with the run");
}

#[test]
fn redo_of_a_trash_step_moves_its_files_in_the_background() {
    let dir = Scratch::new("redo-background");
    let (mut h, ids, paths, gate) = app_gated(&dir, &["slow/a.jpg", "slow/b.jpg"]);
    run(&mut h, "library.select", json!({"ids": ids}));
    run(&mut h, "dialog.trashFiles", json!({}));
    confirm_and_go(&mut h);
    gate.open();
    assert!(h.step_until(SETTLE, |h| h.app.trash_run.is_none()));
    run(&mut h, "edit.undo", json!({}));
    assert!(ids.iter().all(|id| in_library(&h, *id)) && paths.iter().all(|p| exists(p)));
    // the window's own redo answers at once, with its files still on their way
    gate.close();
    let before = gate.arrived();
    let r = h.app.run("edit.redo", json!({})).unwrap();
    assert_eq!(r["pending"], true, "{r}");
    assert!(h.step_until(T, |_| gate.arrived() > before), "a worker is moving the first file");
    assert!(ids.iter().all(|id| !in_library(&h, *id)), "the catalog step is done");
    assert!(paths.iter().all(|p| exists(p)), "the files wait for the worker");
    assert!(h.app.session.trash_busy());
    let listed = rows(&mut h);
    assert!(listed.iter().any(|r| r["kind"] == "trashHistory"), "{listed:?}");
    gate.open();
    assert!(h.step_until(SETTLE, |h| !h.app.session.trash_busy() && h.app.tasks.is_empty()), "the work ends");
    assert!(paths.iter().all(|p| !exists(p)));
    // what reverses it was stored when the worker reported back; a control request is answered
    // when the files are back
    let undone = run(&mut h, "edit.undo", json!({}));
    assert!(undone["undone"].is_string() && undone.get("pending").is_none(), "{undone}");
    assert!(ids.iter().all(|id| in_library(&h, *id)) && paths.iter().all(|p| exists(p)));
    gate.close();
    let reply = h.send("engine.execute", json!({"command": "edit.redo", "params": {}})).unwrap();
    let before = gate.arrived();
    assert!(h.step_until(T, |_| gate.arrived() > before));
    assert!(reply.try_recv().is_err(), "not answered while the files are on their way");
    gate.open();
    assert!(h.step_until(SETTLE, |h| h.app.tasks.is_empty()));
    let reply = reply.try_recv().expect("answered when the work ended");
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(paths.iter().all(|p| !exists(p)));
}

#[test]
fn move_files_to_trash_waits_for_the_file_work_of_a_redo() {
    let dir = Scratch::new("redo-busy");
    let (mut h, ids, paths, gate) = app_gated(&dir, &["slow/a.jpg", "b.jpg"]);
    run(&mut h, "dialog.trashFiles", json!({}));
    confirm_and_go(&mut h);
    gate.open();
    assert!(h.step_until(SETTLE, |h| h.app.trash_run.is_none()));
    run(&mut h, "edit.undo", json!({}));
    gate.close();
    let before = gate.arrived();
    h.app.run("edit.redo", json!({})).unwrap();
    assert!(h.step_until(T, |_| gate.arrived() > before), "a worker is moving the file");
    h.app.session.selection.ids = vec![PhotoId(ids[1])];
    assert!(!crate::menus::ui_enabled(&h.app, "dialog.trashFiles"));
    let refused = h.app.run("dialog.trashFiles", json!({})).unwrap_err();
    assert!(refused.contains("already being moved"), "{refused}");
    assert_eq!(h.app.ui.dialog, None, "no question that could not be answered");
    gate.open();
    assert!(h.step_until(SETTLE, |h| !h.app.session.trash_busy() && h.app.tasks.is_empty()), "the work ends");
    assert!(crate::menus::ui_enabled(&h.app, "dialog.trashFiles") && exists(&paths[1]));
}

#[test]
fn cancelling_the_row_keeps_the_photos_not_reached() {
    let dir = Scratch::new("row-cancel");
    let (mut h, ids, paths, gate) = app_gated(&dir, &["slow/a.jpg", "slow/b.jpg", "slow/c.jpg"]);
    run(&mut h, "library.select", json!({"ids": ids}));
    run(&mut h, "dialog.trashFiles", json!({}));
    confirm_and_go(&mut h);
    assert!(wait_arrived(&mut h, &gate, 1), "the first file is on its way");
    let r = h.request("engine.execute", json!({"command": "activity.cancel", "params": {"all": true}}), T);
    assert_eq!(r["ok"], true, "{r}");
    gate.open();
    assert!(h.step_until(SETTLE, |h| h.app.trash_run.is_none()), "it ends");
    assert!(!in_library(&h, ids[0]) && !exists(&paths[0]), "the file in hand went");
    assert!(ids[1..].iter().all(|id| in_library(&h, *id)) && paths[1..].iter().all(|p| exists(p)), "the others stay");
    assert!(toast(&h).contains("not reached stay in the library: 2"), "{:?}", toast(&h));
}

#[test]
fn cancel_on_the_erase_question_keeps_the_photo_and_asks_no_more() {
    let dir = Scratch::new("erase-cancel");
    let (mut h, ids, paths) = app(&dir, &["nas/a.jpg", "b.jpg"]);
    run(&mut h, "library.select", json!({"ids": ids}));
    run(&mut h, "dialog.trashFiles", json!({}));
    click(&mut h, "button:dialogOk");
    assert!(matches!(h.app.ui.dialog, Some(Dialog::TrashFiles(TrashAsk::Erase { .. }))), "{:?}", h.app.ui.dialog);
    ask(&mut h, "ui.dialog.cancel", json!({}));
    assert!(h.app.trash_run.is_none());
    assert!(!in_library(&h, ids[1]) && !exists(&paths[1]), "the other one went");
    assert!(in_library(&h, ids[0]) && exists(&paths[0]), "Cancel keeps the photo and its file");
    assert_eq!(h.app.ui.dialog, None, "and is not asked about again");
}

#[test]
fn an_import_started_during_a_run_waits_and_goes_in_when_it_ends() {
    let dir = Scratch::new("import-waits");
    let (mut h, ids, paths, gate) = app_gated(&dir, &["slow/a.jpg"]);
    let img = lightcraft_raster::Rgba8 { width: 8, height: 8, data: vec![[7, 8, 9, 255]; 64] };
    let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    let incoming = dir.0.join("incoming");
    std::fs::create_dir_all(&incoming).unwrap();
    std::fs::write(incoming.join("new.png"), png).unwrap();
    run(&mut h, "dialog.trashFiles", json!({}));
    confirm_and_go(&mut h);
    assert!(wait_arrived(&mut h, &gate, 1), "the file is on its way");
    crate::import::start_paths(&mut h.app, vec![incoming.to_string_lossy().to_string()]).unwrap();
    // (the worker has had time to ready its batch: it is held, not refused)
    for _ in 0..30 {
        h.step();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(h.app.import.as_ref().is_some_and(|t| t.failed == 0), "nothing is counted as failed");
    assert_eq!(h.app.session.catalog.photos().count(), 1, "nothing was added while the files moved");
    gate.open();
    assert!(h.step_until(SETTLE, |h| h.app.trash_run.is_none() && h.app.import.is_none()), "both end");
    assert!(!in_library(&h, ids[0]) && !exists(&paths[0]), "the file went to the Trash");
    assert!(h.app.session.catalog.photos().any(|p| matches!(&p.source, Source::File { path } if path.ends_with("new.png"))), "the import went in");
}

#[test]
fn restore_during_a_run_says_why_it_waits() {
    let dir = Scratch::new("restore-waits");
    let (mut h, ids, _paths, gate) = app_gated(&dir, &["slow/a.jpg", "b.jpg"]);
    run(&mut h, "photo.delete", json!({"ids": [ids[1]]}));
    run(&mut h, "library.select", json!({"ids": [ids[0]]}));
    run(&mut h, "dialog.trashFiles", json!({}));
    confirm_and_go(&mut h);
    assert!(wait_arrived(&mut h, &gate, 1), "the file is on its way");
    crate::menubar::run_native_command(&mut h.app, "photo.restore", json!({"ids": [ids[1]]}));
    assert!(toast(&h).contains("being moved to the Trash"), "{:?}", toast(&h));
    gate.open();
    assert!(h.step_until(SETTLE, |h| h.app.trash_run.is_none()));
}

#[test]
fn a_second_move_to_trash_waits_for_the_first() {
    let dir = Scratch::new("second");
    let (mut h, ids, paths, gate) = app_gated(&dir, &["slow/a.jpg", "b.jpg"]);
    run(&mut h, "photo.delete", json!({"ids": ids}));
    run(&mut h, "library.source", json!({"kind": "recentlyDeleted"}));
    run(&mut h, "library.select", json!({"ids": [ids[0]]}));
    run(&mut h, "dialog.trashFiles", json!({}));
    confirm_and_go(&mut h);
    assert!(wait_arrived(&mut h, &gate, 1));
    h.app.session.selection.ids = vec![PhotoId(ids[1])];
    assert!(!crate::menus::ui_enabled(&h.app, "dialog.trashFiles"), "the menu items are off while a run is at work");
    h.view.ctx.enable_accesskit();
    let click = h.request("ui.clickWidget", json!({"id": format!("thumb:{}", ids[1]), "button": "right"}), T);
    assert_eq!(click["ok"], true, "{click}");
    assert!(
        h.step_until(T, |h| {
            h.view.accesskit.as_ref().is_some_and(|tree| {
                tree.nodes.iter().any(|(_, node)| node.label() == Some("Move All Files in Recently Deleted to Trash…") && node.is_disabled())
            })
        }),
        "the context menu exposes Move All as disabled"
    );
    // (the one that is clicked anyway, from a menu of an older frame, says why it does nothing)
    let refused = h.app.run("dialog.trashFiles", json!({})).unwrap_err();
    assert!(refused.contains("already being moved"), "{refused}");
    let r = h.request("engine.execute", json!({"command": "dialog.trashFiles", "params": {}}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert!(r.to_string().contains("already being moved"), "{r}");
    // the Delete question does not offer it either: its answer would lose the Delete
    assert_eq!(h.request("ui.key", json!({"key": "Escape"}), T)["ok"], true);
    h.app.ui.dialog = Some(Dialog::ConfirmDelete { count: 1 });
    h.step();
    assert!(has(&h, "button:dialogOk") && !has(&h, "button:dialogTrashFiles"), "no second answer while files move");
    h.app.ui.dialog = None;
    gate.open();
    assert!(h.step_until(SETTLE, |h| h.app.trash_run.is_none()));
    assert!(!exists(&paths[0]) && exists(&paths[1]));
}

/// A disk found to have no Trash only as its files are tried gets the Erase question after the
/// run; a dialog opened meanwhile is not replaced, and the question comes when it closes.
#[test]
fn a_later_erase_question_waits_for_another_dialog() {
    let dir = Scratch::new("later");
    let (mut h, ids, paths, gate) = app_gated(&dir, &["slow/a.jpg", "far/b.jpg"]);
    run(&mut h, "library.select", json!({"ids": ids}));
    run(&mut h, "dialog.trashFiles", json!({}));
    confirm_and_go(&mut h);
    assert!(wait_arrived(&mut h, &gate, 1));
    let r = h.request("engine.execute", json!({"command": "dialog.rename", "params": {}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(T, |h| matches!(h.app.ui.dialog, Some(Dialog::Rename { .. }))));
    gate.open();
    assert!(h.step_until(SETTLE, |h| h.app.trash_run.is_none()));
    assert!(!exists(&paths[0]) && exists(&paths[1]));
    assert!(matches!(h.app.ui.dialog, Some(Dialog::Rename { .. })), "not replaced: {:?}", h.app.ui.dialog);
    ask(&mut h, "ui.dialog.cancel", json!({}));
    assert!(
        matches!(&h.app.ui.dialog, Some(Dialog::TrashFiles(TrashAsk::Erase { ids: asked, .. })) if *asked == vec![ids[1]]),
        "asked once the window is free: {:?}",
        h.app.ui.dialog
    );
    let asked = h.app.ui.dialog.clone();
    assert!(h.app.run("dialog.trashFiles", json!({})).is_err());
    assert_eq!(h.app.ui.dialog, asked, "another Move Files to Trash does not replace the question");
    // A deferred confirmation must not authorize a replacement at the same path.
    std::fs::write(&paths[1], "a different original").unwrap();
    wait_for_erase(&mut h);
    click(&mut h, "button:dialogOk");
    assert!(in_library(&h, ids[1]));
    assert_eq!(std::fs::read_to_string(&paths[1]).unwrap(), "a different original");
    assert!(toast(&h).contains("not erased"), "{}", toast(&h));
    assert!(matches!(h.app.ui.dialog, Some(Dialog::TrashFiles(TrashAsk::Erase { .. }))), "asked afresh: {:?}", h.app.ui.dialog);
}

#[test]
fn quit_anyway_keeps_running_frames_until_the_file_in_hand_is_settled() {
    let dir = Scratch::new("quit");
    let (mut h, ids, paths, gate) = app_gated(&dir, &["slow/a.jpg", "slow/b.jpg", "slow/c.jpg"]);
    run(&mut h, "library.select", json!({"ids": ids}));
    run(&mut h, "dialog.trashFiles", json!({}));
    confirm_and_go(&mut h);
    assert!(wait_arrived(&mut h, &gate, 1));
    h.app.run("app.quit", json!({})).unwrap();
    h.step();
    assert!(matches!(h.app.quit_prompt, Some(crate::QuitPrompt::Tasks(_))));
    assert!(h.step_until(T, |h| has(h, "button:quitAnyway")));
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "button:quitAnyway"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(T, |h| h.app.quit_waiting_for_trash.is_some()));
    assert!(!h.quit_requested() && h.app.trash_run.is_some() && exists(&paths[0]));
    gate.open();
    assert!(h.step_until(T, Headless::quit_requested));
    assert!(h.app.trash_run.is_none());
    assert!(!in_library(&h, ids[0]) && !exists(&paths[0]), "the file in hand went, and its photo left");
    assert_eq!(std::fs::read_dir(dir.0.join("bin")).unwrap().count(), 1, "it is in the Trash");
    assert!(ids[1..].iter().all(|id| in_library(&h, *id)) && paths[1..].iter().all(|p| exists(p)));
}

#[test]
fn a_stalled_trash_quit_has_a_safe_keyboard_default_and_an_explicit_force_choice() {
    let dir = Scratch::new("force-quit");
    let (mut h, _, paths, gate) = app_gated(&dir, &["slow/a.jpg"]);
    h.view.ctx.enable_accesskit();
    run(&mut h, "dialog.trashFiles", json!({}));
    confirm_and_go(&mut h);
    assert!(wait_arrived(&mut h, &gate, 1));
    h.app.run("app.quit", json!({})).unwrap();
    assert!(h.step_until(T, |h| has(h, "button:quitAnyway")));
    h.step();
    assert_eq!(h.request("ui.clickWidget", json!({"id": "button:quitAnyway"}), T)["ok"], true);
    assert!(h.step_until(T, |h| h.app.quit_waiting_for_trash.is_some()));
    assert!(!h.quit_requested() && !has(&h, "button:quitForce"));
    // #6901: still quitting while it waits, with no question shown
    assert!(h.app.quitting());

    for force in [false, true] {
        h.time += 60.0;
        assert!(h.step_until(T, |h| has(h, "button:quitForce")));
        h.step();
        assert!(!h.quit_requested() && exists(&paths[0]));
        let warning = h.app.quit_prompt.as_ref().unwrap().text();
        assert!(warning.contains("stay in the library") && warning.contains("recorded in the library"), "{warning}");
        let cancel = crate::control::widget_hit(&h.app, "button:quitCancel").unwrap().id.accesskit_id();
        let force_quit = crate::control::widget_hit(&h.app, "button:quitForce").unwrap().id.accesskit_id();
        assert_eq!(h.view.accesskit.as_ref().unwrap().focus, cancel);
        if force {
            assert_eq!(h.request("ui.key", json!({"key": "Tab"}), T)["ok"], true);
            assert_eq!(h.view.accesskit.as_ref().unwrap().focus, force_quit);
        }
        assert_eq!(h.request("ui.key", json!({"key": "Space"}), T)["ok"], true);
        assert!(h.step_until(T, |h| h.app.quit_prompt.is_none()));
        if !force {
            assert!(h.app.quit_waiting_for_trash.is_none() && !h.quit_requested());
            assert!(!h.app.quitting(), "Cancel Quit took it back");
            h.app.run("app.quit", json!({})).unwrap();
            assert!(h.step_until(T, |h| h.app.quit_waiting_for_trash.is_some()));
        }
    }
    assert!(h.step_until(T, Headless::quit_requested));
    assert!(h.app.trash_run.is_some() && exists(&paths[0]), "the stalled worker is still in the file operation");
    gate.open();
    assert!(h.step_until(T, |h| h.app.trash_run.is_none()));
}

#[test]
fn forced_exit_puts_the_file_in_hand_back() {
    let dir = Scratch::new("forced-exit");
    let (mut h, ids, paths, gate) = app_gated(&dir, &["slow/a.jpg", "slow/b.jpg"]);
    run(&mut h, "library.select", json!({"ids": ids}));
    run(&mut h, "dialog.trashFiles", json!({}));
    confirm_and_go(&mut h);
    assert!(wait_arrived(&mut h, &gate, 1));
    // no other library opens meanwhile
    let other = dir.0.join("other/lib");
    let generation = h.app.session.library_generation();
    for command in ["app.openLibrary", "app.newLibrary"] {
        let err = h.app.run(command, json!({"path": other})).unwrap_err();
        assert!(err.contains("Move Files to Trash"), "{err}");
    }
    assert_eq!(h.app.session.library_generation(), generation);
    assert!(!other.exists());
    h.app.quit_force_trash = true;
    h.app.finish_background_file_work_at_exit();
    assert!(h.app.trash_run.is_none());
    gate.open();
    // The worker owns the last extra reference to the bin through result disposal.
    assert!(h.step_until(T, |h| Arc::strong_count(&h.app.session.trash) == 1));
    assert!(paths.iter().all(|p| exists(p)) && ids.iter().all(|id| in_library(&h, *id)));
    assert_eq!(std::fs::read_dir(dir.0.join("bin")).unwrap().count(), 0);
}

/// The exit after a lost window device ([`LightcraftApp::finish_background_file_work_at_exit`],
/// then the library closes) with Move Files to Trash at work, a file held at the gate until a
/// moment after the exit began; `stopped`: the person had already stopped it with the row's ✕.
/// The exit stops the run after the file in hand and waits for it: the file that moved is
/// recorded as trashed, the one not reached stays, and the Trash lease is free before the library
/// closes.
fn exit_waits_for_a_run(stopped: bool) {
    let dir = Scratch::new(if stopped { "exit-run-stopped" } else { "exit-run" });
    let (mut h, ids, paths, gate) = app_gated(&dir, &["slow/a.jpg", "slow/b.jpg"]);
    run(&mut h, "library.select", json!({"ids": ids}));
    run(&mut h, "dialog.trashFiles", json!({}));
    confirm_and_go(&mut h);
    assert!(wait_arrived(&mut h, &gate, 1), "the first file is on its way");
    if stopped {
        let r = h.request("engine.execute", json!({"command": "activity.cancel", "params": {"all": true}}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    // the window is gone: nothing runs frames from here
    let opener = std::thread::spawn({
        let gate = Arc::clone(&gate.0);
        move || {
            std::thread::sleep(Duration::from_millis(300));
            gate.open();
        }
    });
    assert_eq!(h.app.finish_background_file_work_at_exit(), None, "the run ended within the limit");
    assert!(h.app.trash_run.is_none() && !h.app.session.trash_busy(), "the lease is free before the library closes");
    assert!(!in_library(&h, ids[0]) && !exists(&paths[0]), "the file in hand went and is recorded as trashed");
    assert!(in_library(&h, ids[1]) && exists(&paths[1]), "the photo not reached stays with its file");
    assert_eq!(std::fs::read_dir(dir.0.join("bin")).unwrap().count(), 1);
    h.app.session.close_library().unwrap();
    opener.join().unwrap();
}

#[test]
fn the_exit_after_a_lost_window_waits_for_a_move_to_trash_run() {
    exit_waits_for_a_run(false);
}

#[test]
fn the_exit_after_a_lost_window_waits_for_a_run_already_stopped() {
    exit_waits_for_a_run(true);
}

/// Work that does not end (a share that stopped answering) holds the exit only until its limit:
/// then the exit says what to look for, and the library still closes.
#[test]
fn the_exit_after_a_lost_window_gives_up_on_trash_work_at_its_limit() {
    let dir = Scratch::new("exit-limit");
    let (mut h, ids, paths, gate) = app_gated(&dir, &["slow/a.jpg"]);
    run(&mut h, "library.select", json!({"ids": ids}));
    run(&mut h, "dialog.trashFiles", json!({}));
    confirm_and_go(&mut h);
    assert!(wait_arrived(&mut h, &gate, 1));
    h.app.exit_file_work_wait = Duration::from_millis(200);
    let t0 = std::time::Instant::now();
    let told = h.app.finish_background_file_work_at_exit().expect("the person is told");
    assert!(t0.elapsed() >= Duration::from_millis(200) && t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
    assert!(told.contains("Trash") && told.contains("missing"), "{told}");
    assert!(h.app.session.trash_busy() && exists(&paths[0]), "the work is still held");
    h.app.session.close_library().unwrap();
    assert!(h.app.trash_run.is_none(), "Drop must not rejoin the detached run");
    assert_eq!(h.app.finish_background_file_work_at_exit().as_deref(), Some(told.as_str()), "a second call keeps the timeout verdict");
    let bin = Arc::clone(&h.app.session.trash);
    drop(h);
    assert!(exists(&paths[0]), "the mover was still blocked through Drop");
    gate.open();
    let start = std::time::Instant::now();
    while Arc::strong_count(&bin) > 1 && start.elapsed() < T {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(Arc::strong_count(&bin), 1, "the detached worker finished");
    assert!(exists(&paths[0]), "the detached worker put the original back");
    assert_eq!(std::fs::read_dir(dir.0.join("bin")).unwrap().count(), 0);
}

fn ready_unrelated_edit(app: &mut LightcraftApp, id: u64) {
    const LABEL: &str = "Rating from a ready background task";
    crate::tasks::spawn(
        app,
        LABEL,
        None,
        || (),
        move |app, _, ()| {
            app.run("photo.rate", json!({"rating": 3, "ids": [id]})).unwrap();
        },
    )
    .unwrap();
    crate::tasks::wait_until_ready(app, LABEL);
}

#[test]
fn exit_without_trash_work_does_not_apply_a_ready_edit() {
    let dir = Scratch::new("exit-no-trash");
    let (mut h, ids, _, _) = app_gated(&dir, &["a.jpg"]);
    ready_unrelated_edit(&mut h.app, ids[0]);
    assert_eq!(h.app.finish_background_file_work_at_exit(), None);
    assert_eq!(h.app.session.catalog.photo(PhotoId(ids[0])).unwrap().rating, 0);
    assert!(!h.app.tasks.is_empty(), "exit left the unrelated completion in its queue");
}

/// The exit after a lost window device ([`LightcraftApp::finish_background_file_work_at_exit`],
/// then the library closes), with the file work of an Undo (`undo`) or Redo held at the gate
/// until a moment after the exit began: the exit waits for it, so the files are where the
/// catalog says, the Trash lease is free and the history entry's Trash step is recorded before
/// the library closes.
fn exit_waits_for_history_file_work(undo: bool) {
    let dir = Scratch::new(if undo { "exit-undo" } else { "exit-redo" });
    let folder = if undo { "held" } else { "slow" };
    let (mut h, ids, paths, gate) = app_gated(&dir, &[&format!("{folder}/a.jpg"), &format!("{folder}/b.jpg")]);
    run(&mut h, "library.select", json!({"ids": ids}));
    run(&mut h, "dialog.trashFiles", json!({}));
    confirm_and_go(&mut h);
    gate.open();
    assert!(h.step_until(SETTLE, |h| h.app.trash_run.is_none() && !h.app.session.trash_busy()));
    if !undo {
        run(&mut h, "edit.undo", json!({}));
        assert!(h.step_until(SETTLE, |h| !h.app.session.trash_busy() && h.app.tasks.is_empty()));
    }
    assert_eq!(paths.iter().all(|p| exists(p)), !undo);
    gate.close();
    let before = gate.arrived();
    let r = h.app.run(if undo { "edit.undo" } else { "edit.redo" }, json!({})).unwrap();
    assert_eq!(r["pending"], true, "{r}");
    assert!(h.step_until(T, |_| gate.arrived() > before), "a worker is at the first file");
    assert!(h.app.session.trash_busy());
    if undo {
        ready_unrelated_edit(&mut h.app, ids[0]);
    }
    // the window is gone: nothing runs frames from here
    let opener = std::thread::spawn({
        let gate = Arc::clone(&gate.0);
        move || {
            std::thread::sleep(Duration::from_millis(300));
            gate.open();
        }
    });
    assert_eq!(h.app.finish_background_file_work_at_exit(), None, "the work finished within the limit");
    assert!(!h.app.session.trash_busy(), "the lease is free before the library closes");
    if undo {
        assert_eq!(h.app.session.catalog.photo(PhotoId(ids[0])).unwrap().rating, 0, "exit did not apply the ready edit");
        assert_eq!(h.app.tasks.labels(), ["Rating from a ready background task"]);
    } else {
        assert!(h.app.tasks.is_empty(), "the Redo completion was taken");
    }
    assert!(paths.iter().all(|p| exists(p) == undo), "the files are where the catalog says");
    assert!(ids.iter().all(|id| in_library(&h, *id) == undo));
    // the step that reverses it was recorded: undoing (redoing) it moves the files again at once
    let (again, files) = h.app.session.execute_trash_history_apart(if undo { "edit.redo" } else { "edit.undo" }, &json!({}));
    again.unwrap();
    let files = files.expect("the reversing step has file work, not a pending step");
    gate.open();
    files.run().finish(&mut h.app.session);
    assert!(paths.iter().all(|p| exists(p) != undo), "the recorded step moved the files");
    h.app.session.close_library().unwrap();
    opener.join().unwrap();
}

#[test]
fn the_exit_after_a_lost_window_waits_for_the_file_work_of_an_undo() {
    exit_waits_for_history_file_work(true);
}

#[test]
fn the_exit_after_a_lost_window_waits_for_the_file_work_of_a_redo() {
    exit_waits_for_history_file_work(false);
}

/// A quit the person forced past the wait for Trash work does not wait at the exit either.
#[test]
fn a_forced_quit_does_not_wait_for_the_file_work_of_an_undo() {
    let dir = Scratch::new("exit-forced-undo");
    let (mut h, ids, paths, gate) = app_gated(&dir, &["held/a.jpg"]);
    run(&mut h, "library.select", json!({"ids": ids}));
    run(&mut h, "dialog.trashFiles", json!({}));
    confirm_and_go(&mut h);
    gate.open();
    assert!(h.step_until(SETTLE, |h| h.app.trash_run.is_none() && !h.app.session.trash_busy()));
    gate.close();
    let before = gate.arrived();
    h.app.run("edit.undo", json!({})).unwrap();
    assert!(h.step_until(T, |_| gate.arrived() > before));
    h.app.quit_force_trash = true;
    let t0 = std::time::Instant::now();
    assert_eq!(h.app.finish_background_file_work_at_exit(), None);
    assert!(t0.elapsed() < Duration::from_secs(5), "{:?}", t0.elapsed());
    assert!(h.app.session.trash_busy() && !exists(&paths[0]), "the work is still held");
    gate.open();
    assert!(h.step_until(SETTLE, |h| !h.app.session.trash_busy() && h.app.tasks.is_empty()));
    assert!(exists(&paths[0]));
}

#[test]
fn an_applied_trash_run_reports_its_moves_and_offers_erase_when_saving_fails() {
    let dir = Scratch::new("not-saved");
    let store = super::quit_unsaved::Unplugged::default();
    let mut session = lightcraft_engine::Session::new();
    session
        .open_library_in(
            lightcraft_engine::library::LibraryStores {
                dir: dir.0.join("lib"),
                catalog: Box::new(store.clone()),
                files: Box::new(lightcraft_catalog::MemStore::new()),
                on_disk: false,
            },
            false,
        )
        .unwrap();
    let (mut h, ids, paths, gate) = app_in(session, &dir, &["slow/a.jpg", "far/b.jpg"]);
    run(&mut h, "library.select", json!({"ids": ids}));
    run(&mut h, "dialog.trashFiles", json!({}));
    confirm_and_go(&mut h);
    assert!(wait_arrived(&mut h, &gate, 1));
    store.unplug();
    gate.open();
    assert!(h.step_until(T, |h| h.app.trash_run.is_none()));
    assert!(h.app.session.unsaved().is_some());
    assert!(!in_library(&h, ids[0]) && !exists(&paths[0]));
    assert!(in_library(&h, ids[1]) && exists(&paths[1]));
    assert!(toast(&h).contains("Files moved to the Trash: 1") && toast(&h).contains("drive unplugged"), "{}", toast(&h));
    assert!(matches!(&h.app.ui.dialog, Some(Dialog::TrashFiles(TrashAsk::Erase { ids: asked, .. })) if *asked == [ids[1]]));
}

#[test]
fn the_summary_counts_what_happened_and_names_no_zero() {
    let dir = Scratch::new("summary");
    let (mut h, _, _) = app(&dir, &["a.jpg"]);
    let library = h.app.session.library_generation();
    crate::panels::trash_files::report(&mut h.app, &json!({"trashed": 1, "erased": 0, "removed": 1}), library, false);
    assert!(toast(&h).contains("Files moved to the Trash: 1"), "{}", toast(&h));
    crate::panels::trash_files::report(&mut h.app, &json!({"trashed": 0, "erased": 0, "removed": 1, "missing": 1}), library, false);
    assert!(!toast(&h).contains("Trash: 0") && toast(&h).contains("already gone"), "{}", toast(&h));
}

#[test]
fn a_file_that_can_t_be_moved_stays_with_its_photo_and_a_notice_says_why() {
    let dir = Scratch::new("in-use");
    let (mut h, ids, paths) = app(&dir, &["a.jpg", "stuck.jpg"]);
    run(&mut h, "library.select", json!({"ids": ids}));
    run(&mut h, "dialog.trashFiles", json!({}));
    click(&mut h, "button:dialogOk");
    assert!(!in_library(&h, ids[0]) && in_library(&h, ids[1]) && exists(&paths[1]));
    assert!(toast(&h).contains("in use"), "{:?}", toast(&h));
    // nothing could go at all: the refusal is the notice
    run(&mut h, "library.select", json!({"ids": [ids[1]]}));
    run(&mut h, "dialog.trashFiles", json!({}));
    click(&mut h, "button:dialogOk");
    assert!(in_library(&h, ids[1]) && exists(&paths[1]));
    assert!(toast(&h).contains("in use"), "{:?}", toast(&h));
    assert_eq!(h.app.ui.dialog, None);
}

#[test]
fn nothing_to_move_is_not_asked_about() {
    let dir = Scratch::new("nothing");
    let (mut h, _, _) = app(&dir, &["a.jpg"]);
    // nothing in Recently Deleted
    let r = h.request("engine.execute", json!({"command": "dialog.trashFiles", "params": {"recentlyDeleted": true}}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(h.app.ui.dialog, None);
}

/// A key can open the question; no key can be given to the command behind it.
#[test]
fn no_shortcut_can_move_files_without_the_question() {
    let ids: Vec<&str> = crate::shortcuts::bindable().iter().map(|b| b.id).collect();
    assert!(ids.contains(&"dialog.trashFiles") && !ids.contains(&"photo.trashFiles"), "only the question");
}

/// The Erase question, which cannot be undone as far as the files go, and the Trash question
/// beside it, are never the eye-catching default: their confirm stays plain.
#[test]
fn the_questions_of_moving_files_confirm_with_a_plain_button() {
    use crate::panels::dialogs::{ConfirmStyle, confirm_style};
    let dir = Scratch::new("plain");
    let (mut h, ids, _) = app(&dir, &["a.jpg", "nas/b.jpg"]);
    run(&mut h, "library.select", json!({"ids": ids}));
    run(&mut h, "dialog.trashFiles", json!({}));
    assert!(matches!(&h.app.ui.dialog, Some(Dialog::TrashFiles(TrashAsk::Trash { .. }))));
    assert_eq!(confirm_style(h.app.ui.dialog.as_ref().unwrap()), ConfirmStyle::Plain);
    click(&mut h, "button:dialogOk");
    assert!(matches!(&h.app.ui.dialog, Some(Dialog::TrashFiles(TrashAsk::Erase { .. }))));
    assert_eq!(confirm_style(h.app.ui.dialog.as_ref().unwrap()), ConfirmStyle::Plain);
}
