//! Photos dragged from the grid onto a Folders row move there on disk: the row lights up, the
//! dragged label says where they will go, a closed folder held under the pointer opens, and a
//! release asks first (unless the person said not to), then moves the files (one undo step).
//! Photos that can't go there, or are there already, say so and stay where they are. A folder's
//! menu does the same with Move Selected Photos Here, grayed out until photos are selected.
//! Local's rows take the drop too, Local photos included, which stay out of My Photos.

use std::path::{Path, PathBuf};

use egui::{Pos2, Rect};
use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

/// A scratch folder that goes away with the test, however it ends.
struct Root(PathBuf);

impl std::ops::Deref for Root {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.0
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Folders `trip` and `home` in a fresh temporary folder, with a photo file in each.
fn folders(tag: &str) -> (Root, PathBuf, PathBuf) {
    let root = Root(std::env::temp_dir().join(format!("lc-folder-drop-{tag}-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&*root);
    let (trip, home) = (root.join("trip"), root.join("home"));
    for (dir, file) in [(&trip, "beach.png"), (&home, "garden.png")] {
        std::fs::create_dir_all(dir).unwrap();
        let img = lightcraft_raster::Rgba8 { width: 8, height: 8, data: vec![[90, 120, 160, 255]; 64] };
        let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        std::fs::write(dir.join(file), png).unwrap();
    }
    (root, trip, home)
}

/// The photos at `paths` in the catalog (`local`: browsed, not in the library), in the grid with
/// the sidebar out, tall enough for the Folders section.
fn app(paths: &[(PathBuf, bool)]) -> Headless {
    app_prepared(paths, |_| {})
}

/// [`app`], with `prepare` run on the app before its first frame.
fn app_prepared(paths: &[(PathBuf, bool)], prepare: impl FnOnce(&mut LightcraftApp)) -> Headless {
    use lightcraft_catalog::{Op, Photo, Source};
    let mut session = lightcraft_engine::Session::new().with_fs();
    for (path, local) in paths {
        let id = session.catalog.alloc_photo_id();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let mut p = Photo::new(id, Source::File { path: path.to_string_lossy().into() }, &name, "PNG", 8, 8, "2026-01-01T10:00:00");
        p.local = *local;
        session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let mut app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    prepare(&mut app);
    let mut h = Headless::new(app, [1300.0, 1600.0], 1.0);
    let r = h.request("ui.set", json!({"view": "photoGrid", "leftPanel": true, "sidebar": ["folders"]}), std::time::Duration::from_secs(10));
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..6 {
        h.step();
    }
    h
}

fn widget(h: &Headless, id: &str) -> Option<Rect> {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r)
}

/// How the Folders section names `dir` in widget ids: with `/` separators, on Windows too.
fn folder_key(dir: &Path) -> String {
    dir.to_string_lossy().replace('\\', "/")
}

fn folder_row(h: &Headless, dir: &Path) -> Option<Rect> {
    widget(h, &format!("source:libfolder:{}", folder_key(dir)))
}

fn id_of(h: &Headless, file: &str) -> u64 {
    h.app.session.catalog.photos().find(|p| p.file_name == file).map(|p| p.id.0).unwrap()
}

fn press(h: &mut Headless, at: Pos2) {
    h.app.synthetic.push(egui::Event::PointerMoved(at));
    h.app.synthetic.push(egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    });
    h.step();
}

/// Move the pointer, pressed, from `from` to `to` over a few frames.
fn glide(h: &mut Headless, from: Pos2, to: Pos2) {
    for i in 1..=8 {
        h.app.synthetic.push(egui::Event::PointerMoved(from + (to - from) * (i as f32 / 8.0)));
        h.step();
    }
}

fn release(h: &mut Headless, at: Pos2) {
    h.app.synthetic.push(egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    h.step();
    h.step();
}

/// What the dragged label says this frame instead of the count, if a drop target set it.
fn hint(h: &Headless) -> Option<String> {
    h.view.ctx.data(|d| d.get_temp::<(u64, String)>(egui::Id::unique("drag-photos-hint"))).map(|(_, text)| text)
}

/// Click a widget the way a person does: the control channel moves to it, presses and releases there (the
/// framework gives a press to the part the pointer was over in the pass before, which it takes care of).
fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), std::time::Duration::from_secs(10));
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
}

fn toast(h: &Headless) -> String {
    h.app.ui.toast.as_ref().map(|(t, _, _)| t.clone()).unwrap_or_default()
}

#[test]
fn photos_dropped_on_a_folder_move_there_on_disk() {
    let (root, trip, home) = folders("move");
    let mut h = app(&[(trip.join("beach.png"), false), (home.join("garden.png"), false)]);
    let beach = id_of(&h, "beach.png");
    // the two folders sit in one that starts closed: only it is there to drop on
    let parent = folder_row(&h, &root).unwrap_or_else(|| {
        panic!("the folder holding both: {:?}", h.app.widgets.iter().filter(|(w, _)| w.starts_with("source:")).collect::<Vec<_>>())
    });
    assert!(folder_row(&h, &home).is_none(), "closed");
    // Given the beach photo dragged from the grid and held over the closed folder
    let from = widget(&h, &format!("thumb:{beach}")).unwrap().center();
    press(&mut h, from);
    glide(&mut h, from, parent.center());
    assert_eq!(h.app.ui.dragging_photos, Some(vec![beach]));
    for _ in 0..60 {
        h.step();
    }
    // Then it opens, so a folder inside it can be reached
    let target = folder_row(&h, &home).expect("held over, the folder opened");
    // When it is brought over home: the label says where it will go
    glide(&mut h, parent.center(), target.center());
    assert_eq!(hint(&h).as_deref(), Some("Move 1 file to “home”"));
    // and released there: it asks first, nothing moved yet
    release(&mut h, target.center());
    assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::MovePhotos { .. })), "{:?}", h.app.ui.dialog);
    assert!(trip.join("beach.png").is_file(), "not before Move");
    h.step();
    click(&mut h, "button:dialogOk");
    // Then the file moved, the photo follows it, and the toast says Undo moves it back
    assert!(home.join("beach.png").is_file() && !trip.join("beach.png").exists(), "moved on disk");
    let photo = h.app.session.catalog.photo(lightcraft_catalog::PhotoId(beach)).unwrap();
    assert!(matches!(&photo.source, lightcraft_catalog::Source::File { path } if Path::new(path) == home.join("beach.png")));
    assert!(toast(&h).starts_with("Moved 1 file to “home”. Edit → Undo moves them back."), "{}", toast(&h));
    assert!(h.app.ui.dragging_photos.is_none(), "the drag ended");
    // and one Undo moves it back
    h.app.run("edit.undo", json!({})).unwrap();
    assert!(trip.join("beach.png").is_file() && !home.join("beach.png").exists(), "back where it was");
}

/// The photo context menu's Move to Folder… moves the files as a drop does: the photos that leave
/// the folder on show leave the selection too (nothing done next reaches a photo no longer on
/// screen), and the toast says where they went.
#[test]
fn move_to_folder_from_the_context_menu_leaves_no_hidden_photo_selected() {
    let (_root, trip, home) = folders("context-menu");
    std::fs::copy(trip.join("beach.png"), trip.join("dunes.png")).unwrap();
    let into = home.to_string_lossy().to_string();
    let mut h = app_prepared(&[(trip.join("beach.png"), false), (trip.join("dunes.png"), false), (home.join("garden.png"), false)], |app| {
        app.services.pick_folder = Some(Box::new(move || Some(into.clone())));
    });
    let beach = id_of(&h, "beach.png");
    h.app.run("library.source", json!({"kind": "libraryFolder", "path": trip.to_string_lossy()})).unwrap();
    h.app.run("library.select", json!({"ids": [beach], "active": beach})).unwrap();
    for _ in 0..4 {
        h.step();
    }
    let thumb = widget(&h, &format!("thumb:{beach}")).expect("the beach photo in the grid");
    let r = h.request("ui.click", json!({"x": thumb.center().x, "y": thumb.center().y, "button": "right"}), std::time::Duration::from_secs(10));
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    click(&mut h, "button:contextMoveToFolder");
    assert!(home.join("beach.png").is_file(), "moved on disk");
    let dunes = lightcraft_catalog::PhotoId(id_of(&h, "dunes.png"));
    let visible = h.app.session.visible_cloned();
    assert!(visible.contains(&dunes) && !visible.contains(&lightcraft_catalog::PhotoId(beach)), "{visible:?}");
    let sel = &h.app.session.selection;
    assert!(
        !sel.contains(lightcraft_catalog::PhotoId(beach)) && sel.active != Some(lightcraft_catalog::PhotoId(beach)),
        "the moved photo left the view and the selection: {sel:?}"
    );
    assert!(toast(&h).starts_with("Moved 1 file to “home”."), "{}", toast(&h));
}

/// A selection set with a repeated id holds each photo once, so the drag carries it once.
#[test]
fn a_drag_after_selecting_with_a_repeated_id_carries_each_photo_once() {
    let (_root, trip, home) = folders("dedupe");
    let mut h = app(&[(trip.join("beach.png"), false), (home.join("garden.png"), false)]);
    let (beach, garden) = (id_of(&h, "beach.png"), id_of(&h, "garden.png"));
    h.app.run("library.select", json!({"ids": [beach, garden, beach], "active": beach})).unwrap();
    let from = widget(&h, &format!("thumb:{beach}")).unwrap().center();
    press(&mut h, from);
    glide(&mut h, from, from + egui::vec2(60.0, 60.0));
    assert_eq!(h.app.ui.dragging_photos, Some(vec![beach, garden]));
    release(&mut h, from);
}

#[test]
fn local_photos_are_refused_with_the_reason() {
    let (_root, trip, home) = folders("local");
    // the garden photo imported; the beach one only looked at under Local, where the grid shows it
    let mut h = app(&[(home.join("garden.png"), false)]);
    let r = h.request(
        "engine.execute",
        json!({"command": "library.browse", "params": {"path": trip.to_string_lossy()}}),
        std::time::Duration::from_secs(10),
    );
    assert_eq!(r["ok"], true, "{r}");
    // (the folder is read in the background)
    let shown = |h: &Headless| {
        h.app.session.catalog.photos().any(|p| p.file_name == "beach.png") && h.app.widgets.iter().any(|(w, _)| w.starts_with("thumb:"))
    };
    h.step_until(std::time::Duration::from_secs(20), |h| shown(h));
    let beach = id_of(&h, "beach.png");
    assert!(h.app.session.catalog.photo(lightcraft_catalog::PhotoId(beach)).unwrap().local);
    let target = folder_row(&h, &home).expect("the imported folder");
    let from = widget(&h, &format!("thumb:{beach}")).unwrap().center();
    press(&mut h, from);
    glide(&mut h, from, target.center());
    // Then the row says it can't take them, and a release says why
    assert_eq!(hint(&h).as_deref(), Some("Can't be moved here"));
    release(&mut h, target.center());
    assert!(trip.join("beach.png").is_file() && !home.join("beach.png").exists(), "stays");
    assert!(toast(&h).contains("Add to My Photos"), "{}", toast(&h));
}

#[test]
fn photos_already_in_the_folder_stay_put() {
    let (root, trip, home) = folders("here");
    let mut h = app(&[(trip.join("beach.png"), false), (home.join("garden.png"), false)]);
    // open the folder holding both
    click(&mut h, &format!("libraryFolderToggle:{}", folder_key(&root)));
    let target = folder_row(&h, &home).expect("opened");
    let garden = id_of(&h, "garden.png");
    h.app.synthetic.push(egui::Event::PointerMoved(target.center()));
    h.app.synthetic.push(egui::Event::PointerButton {
        pos: target.center(),
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    });
    h.step();
    h.step();
    // a drag exists only with a button down: the photos are picked up once it is
    h.app.ui.dragging_photos = Some(vec![garden]);
    h.step();
    assert_eq!(hint(&h).as_deref(), Some("Already in “home”"));
    let undo = h.app.session.undo.len();
    release(&mut h, target.center());
    assert!(home.join("garden.png").is_file());
    assert_eq!(h.app.session.undo.len(), undo, "nothing done");
}

/// Open the folder holding `home`, add `extra_copies` photos at `trip/beach.png` (virtual copies of
/// the same file), hold the ids `pick` chooses over `home` and say what the label reads.
fn hint_over_home(tag: &str, extra_copies: usize, demo: bool, pick: impl Fn(&Headless) -> Vec<u64>) -> Option<String> {
    use lightcraft_catalog::{Op, Photo, Source};
    let (root, trip, home) = folders(tag);
    let mut h = app(&[(trip.join("beach.png"), false), (home.join("garden.png"), false)]);
    for _ in 0..extra_copies {
        let id = h.app.session.catalog.alloc_photo_id();
        let p =
            Photo::new(id, Source::File { path: trip.join("beach.png").to_string_lossy().into() }, "beach.png", "PNG", 8, 8, "2026-01-01T10:00:00");
        h.app.session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    if demo {
        let id = h.app.session.catalog.alloc_photo_id();
        let p = Photo::new(id, Source::Demo { scene: 1 }, "demo.jpg", "JPEG", 8, 8, "2026-01-01T10:00:00");
        h.app.session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    click(&mut h, &format!("libraryFolderToggle:{}", folder_key(&root)));
    let target = folder_row(&h, &home).expect("opened");
    press(&mut h, target.center());
    h.step();
    // a drag exists only with a button down: the photos are picked up once it is
    h.app.ui.dragging_photos = Some(pick(&h));
    h.step();
    hint(&h)
}

#[test]
fn the_label_counts_only_the_photos_a_drop_moves() {
    // one already in home, one outside it
    let text = hint_over_home("count", 0, false, |h| vec![id_of(h, "garden.png"), id_of(h, "beach.png")]);
    assert_eq!(text.as_deref(), Some("Move 1 file to “home”"));
}

#[test]
fn a_photo_without_a_file_is_refused_not_moved_or_already_there() {
    let text = hint_over_home("demo", 0, true, |h| vec![id_of(h, "demo.jpg")]);
    assert_eq!(text.as_deref(), Some("Can't be moved here"));
}

#[test]
fn virtual_copies_of_one_file_count_once() {
    // the master and a virtual copy of beach.png: one file moves
    let text =
        hint_over_home("copies", 1, false, |h| h.app.session.catalog.photos().filter(|p| p.file_name == "beach.png").map(|p| p.id.0).collect());
    assert_eq!(text.as_deref(), Some("Move 1 file to “home”"));
}

/// What the question asked after the photos `pick` chooses are dropped on `home` says it moves.
fn question_over_home(tag: &str, extra_copies: usize, pick: impl Fn(&Headless) -> Vec<u64>) -> String {
    use lightcraft_catalog::{Op, Photo, Source};
    let (root, trip, home) = folders(tag);
    let mut h = app(&[(trip.join("beach.png"), false), (home.join("garden.png"), false)]);
    assert!(h.app.ui.settings.ask_before_move);
    for _ in 0..extra_copies {
        let id = h.app.session.catalog.alloc_photo_id();
        let p =
            Photo::new(id, Source::File { path: trip.join("beach.png").to_string_lossy().into() }, "beach.png", "PNG", 8, 8, "2026-01-01T10:00:00");
        h.app.session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    click(&mut h, &format!("libraryFolderToggle:{}", folder_key(&root)));
    let target = folder_row(&h, &home).expect("opened");
    press(&mut h, target.center());
    h.step();
    h.app.ui.dragging_photos = Some(pick(&h));
    h.step();
    release(&mut h, target.center());
    h.step();
    assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::MovePhotos { .. })), "{:?}", h.app.ui.dialog);
    h.painted_text().into_iter().find(|t| t.starts_with("Move ") && t.ends_with('?')).unwrap_or_default()
}

#[test]
fn the_question_counts_virtual_copies_of_one_file_once_like_the_label() {
    let text = question_over_home("q-copies", 1, |h| h.app.session.catalog.photos().filter(|p| p.file_name == "beach.png").map(|p| p.id.0).collect());
    assert_eq!(text, "Move 1 file to “home”?");
}

#[test]
fn the_question_leaves_out_a_photo_already_in_the_folder_like_the_label() {
    let text = question_over_home("q-count", 0, |h| vec![id_of(h, "garden.png"), id_of(h, "beach.png")]);
    assert_eq!(text, "Move 1 file to “home”?");
}

#[test]
fn photos_that_leave_the_view_leave_the_selection() {
    let (_root, trip, home) = folders("selection");
    std::fs::copy(trip.join("beach.png"), trip.join("dunes.png")).unwrap();
    let mut h = app(&[(trip.join("beach.png"), false), (trip.join("dunes.png"), false), (home.join("garden.png"), false)]);
    // shown by folder: trip's two photos, both selected
    let r = h.request(
        "engine.execute",
        json!({"command": "library.source", "params": {"kind": "libraryFolder", "path": trip.to_string_lossy()}}),
        std::time::Duration::from_secs(10),
    );
    assert_eq!(r["ok"], true, "{r}");
    let (beach, dunes) = (id_of(&h, "beach.png"), id_of(&h, "dunes.png"));
    h.app.session.selection =
        lightcraft_engine::Selection { ids: vec![lightcraft_catalog::PhotoId(beach)], active: Some(lightcraft_catalog::PhotoId(beach)) };
    for _ in 0..4 {
        h.step();
    }
    let target = folder_row(&h, &home).expect("the other folder is listed beside it");
    let from = widget(&h, &format!("thumb:{beach}")).unwrap().center();
    press(&mut h, from);
    glide(&mut h, from, target.center());
    release(&mut h, target.center());
    h.step();
    click(&mut h, "button:dialogOk");
    assert!(home.join("beach.png").is_file(), "moved");
    // it left trip's view, and the selection with it: a Delete next can't reach it unseen
    assert!(!h.app.session.selection.contains(lightcraft_catalog::PhotoId(beach)), "{:?}", h.app.session.selection);
    assert!(h.app.session.visible_cloned().contains(&lightcraft_catalog::PhotoId(dunes)));
}

#[test]
fn a_folder_left_and_come_back_to_waits_again_before_opening() {
    let (root, trip, home) = folders("spring");
    let mut h = app(&[(trip.join("beach.png"), false), (home.join("garden.png"), false)]);
    let beach = id_of(&h, "beach.png");
    let parent = folder_row(&h, &root).unwrap();
    let from = widget(&h, &format!("thumb:{beach}")).unwrap().center();
    press(&mut h, from);
    // over the closed folder for a moment, then away, longer than it waits
    glide(&mut h, from, parent.center());
    glide(&mut h, parent.center(), from);
    for _ in 0..60 {
        h.step();
    }
    // back over it: it doesn't open at once
    glide(&mut h, from, parent.center());
    assert!(folder_row(&h, &home).is_none(), "came back to: it waits again");
    for _ in 0..60 {
        h.step();
    }
    assert!(folder_row(&h, &home).is_some(), "held: it opens");
    release(&mut h, parent.center());
}

/// Drag the beach photo from the grid onto `target` and let go.
fn drop_beach(h: &mut Headless, beach: u64, target: Rect) {
    let from = widget(h, &format!("thumb:{beach}")).unwrap().center();
    press(h, from);
    glide(h, from, target.center());
    release(h, target.center());
    h.step();
}

#[test]
fn cancelling_the_question_moves_nothing() {
    let (root, trip, home) = folders("cancel");
    let mut h = app(&[(trip.join("beach.png"), false), (home.join("garden.png"), false)]);
    let beach = id_of(&h, "beach.png");
    let target = folder_row(&h, &home).unwrap_or_else(|| folder_row(&h, &root).unwrap());
    let target = if folder_row(&h, &home).is_some() {
        target
    } else {
        click(&mut h, &format!("libraryFolderToggle:{}", folder_key(&root)));
        folder_row(&h, &home).unwrap()
    };
    let undo = h.app.session.undo.len();
    drop_beach(&mut h, beach, target);
    assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::MovePhotos { .. })));
    click(&mut h, "button:dialogCancel");
    assert!(h.app.ui.dialog.is_none());
    assert!(trip.join("beach.png").is_file() && !home.join("beach.png").exists(), "nothing moved");
    assert_eq!(h.app.session.undo.len(), undo);
}

/// Issue #3822: a slow probe of a moved photo must leave the folder rows in place for the
/// second drop. An erroneous Missing Photos row would move the intended target down.
#[test]
fn dont_ask_again_moves_the_next_drop_at_once() {
    let count = std::time::Duration::from_secs(1);
    let (root, trip, home) = folders("dont-ask");
    std::fs::copy(trip.join("beach.png"), trip.join("dunes.png")).unwrap();
    let photos = [(trip.join("beach.png"), false), (trip.join("dunes.png"), false), (home.join("garden.png"), false)];
    let mut h = app_prepared(&photos, |app| super::missing_count::slow_file_probe(app, count));
    let timeout = std::time::Duration::from_secs(120);
    assert!(h.step_until(timeout, Headless::file_checks_done));
    click(&mut h, &format!("libraryFolderToggle:{}", folder_key(&root)));
    let target = folder_row(&h, &home).unwrap();
    let beach = id_of(&h, "beach.png");
    h.app.session.selection = lightcraft_engine::Selection::single(lightcraft_catalog::PhotoId(beach));
    drop_beach(&mut h, beach, target);
    // the question, with Don't ask again ticked
    click(&mut h, "check:moveDontAsk");
    click(&mut h, "button:dialogOk");
    assert!(home.join("beach.png").is_file());
    assert!(!h.app.ui.settings.ask_before_move, "kept in Settings");
    // the next drop goes at once
    let dunes = id_of(&h, "dunes.png");
    h.app.session.selection = lightcraft_engine::Selection::single(lightcraft_catalog::PhotoId(dunes));
    assert!(h.step_until(timeout, Headless::file_checks_done), "the moved file is checked");
    assert!(h.settle(timeout), "the sidebar settles after the move");
    let target = folder_row(&h, &home).unwrap();
    // nothing moves the folder rows once settled, however long the count takes
    let t0 = std::time::Instant::now();
    while t0.elapsed() < count {
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(folder_row(&h, &home), Some(target), "home stays where the drop aims");
    let from = widget(&h, &format!("thumb:{dunes}")).unwrap().center();
    press(&mut h, from);
    glide(&mut h, from, target.center());
    // (synthetic pointer events reach the app one a frame, the press's two included: one more
    // frame brings the pointer to the end of the glide)
    h.step();
    assert_eq!(hint(&h).as_deref(), Some("Move 1 file to “home”"), "over home");
    release(&mut h, target.center());
    h.step();
    assert!(h.app.ui.dialog.is_none(), "not asked");
    // the move runs within the frame of the drop: a file not there now never moves, and the
    // toast says why
    assert!(home.join("dunes.png").is_file(), "moved without a question (toast: {:?})", toast(&h));
}

#[test]
fn dont_ask_again_is_kept_only_when_the_move_began() {
    let (root, trip, home) = folders("dont-ask-refused");
    let mut h = app(&[(trip.join("beach.png"), false), (home.join("garden.png"), false)]);
    click(&mut h, &format!("libraryFolderToggle:{}", folder_key(&root)));
    let target = folder_row(&h, &home).unwrap();
    let beach = id_of(&h, "beach.png");
    // a file of that name is in the folder already (not in the library): the move is refused
    std::fs::copy(trip.join("beach.png"), home.join("beach.png")).unwrap();
    drop_beach(&mut h, beach, target);
    click(&mut h, "check:moveDontAsk");
    assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::MovePhotos { dont_ask: true, .. })), "ticked");
    click(&mut h, "button:dialogOk");
    assert!(h.app.ui.dialog.is_none(), "the refusal closes the question");
    assert!(trip.join("beach.png").is_file(), "nothing moved");
    assert!(h.app.ui.settings.ask_before_move, "a refused move leaves the question on");
}

/// A confirmation that finds the photos in the folder already (they were moved there while the question was
/// open, or a folder synchronization relinked them) moves nothing, so it doesn't turn the question off either.
#[test]
fn dont_ask_again_is_kept_only_when_a_photo_moved() {
    let (root, trip, home) = folders("dont-ask-already");
    let mut h = app(&[(trip.join("beach.png"), false), (home.join("garden.png"), false)]);
    click(&mut h, &format!("libraryFolderToggle:{}", folder_key(&root)));
    let target = folder_row(&h, &home).unwrap();
    let beach = id_of(&h, "beach.png");
    drop_beach(&mut h, beach, target);
    click(&mut h, "check:moveDontAsk");
    assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::MovePhotos { dont_ask: true, .. })), "ticked");
    // the photo gets there some other way while the question is open
    h.app.run("photo.moveToFolder", json!({"folder": home.to_string_lossy(), "ids": [beach]})).unwrap();
    assert!(home.join("beach.png").is_file());
    click(&mut h, "button:dialogOk");
    assert!(h.app.ui.dialog.is_none());
    assert!(h.app.ui.settings.ask_before_move, "nothing moved: the question stays on");
}

#[test]
fn a_question_left_open_while_another_library_opens_moves_nothing() {
    let (root, trip, home) = folders("other-library");
    let mut h = app(&[(trip.join("beach.png"), false), (home.join("garden.png"), false)]);
    click(&mut h, &format!("libraryFolderToggle:{}", folder_key(&root)));
    let beach = id_of(&h, "beach.png");
    let target = folder_row(&h, &home).unwrap();
    drop_beach(&mut h, beach, target);
    assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::MovePhotos { .. })));
    // another library opens meanwhile (the menu bar and agents reach past a dialog)
    let other = root.join("other-library");
    h.app.session.open_library(other.join("lib"), false).unwrap();
    let r = h.request("ui.dialog.confirm", json!({}), std::time::Duration::from_secs(10));
    assert_eq!(r["ok"], false, "{r}");
    assert!(r["error"].as_str().unwrap_or_default().contains("Another library was opened"), "{r}");
    assert!(trip.join("beach.png").is_file() && !home.join("beach.png").exists(), "nothing moved");
}

/// Folders `a/home` and `b/home` (two of one name) and `trip`, with a photo in each.
fn twin_folders(tag: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("lc-folder-twin-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (trip, a, b) = (root.join("trip"), root.join("a").join("home"), root.join("b").join("home"));
    for (dir, file) in [(&trip, "beach.png"), (&a, "one.png"), (&b, "two.png")] {
        std::fs::create_dir_all(dir).unwrap();
        let img = lightcraft_raster::Rgba8 { width: 8, height: 8, data: vec![[90, 120, 160, 255]; 64] };
        let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        std::fs::write(dir.join(file), png).unwrap();
    }
    (root, trip, a, b)
}

#[test]
fn two_folders_with_one_name_are_told_apart_in_the_label_the_question_and_the_toast() {
    let (root, trip, a, b) = twin_folders("label");
    let mut h = app(&[(trip.join("beach.png"), false), (a.join("one.png"), false), (b.join("two.png"), false)]);
    let toggle = widget(&h, &format!("libraryFolderToggle:{}", folder_key(&root))).unwrap();
    press(&mut h, toggle.center());
    release(&mut h, toggle.center());
    let beach = id_of(&h, "beach.png");
    let from = widget(&h, &format!("thumb:{beach}")).unwrap().center();
    press(&mut h, from);
    // When the photo is brought over each of the two: the label names the folder each one is in
    let (row_a, row_b) = (folder_row(&h, &a).expect("a/home"), folder_row(&h, &b).expect("b/home"));
    glide(&mut h, from, row_a.center());
    // (the label is read from the pointer as the frame before saw it)
    h.step();
    let label_a = hint(&h).expect("a label over a/home");
    glide(&mut h, row_a.center(), row_b.center());
    h.step();
    let label_b = hint(&h).expect("a label over b/home");
    assert!(label_a.starts_with("Move 1 file to “home (") && label_a.ends_with("/a)”"), "{label_a}");
    assert!(label_b.starts_with("Move 1 file to “home (") && label_b.ends_with("/b)”"), "{label_b}");
    // and the question asked on the release says the same
    release(&mut h, row_b.center());
    let Some(crate::state::Dialog::MovePhotos { name, .. }) = &h.app.ui.dialog else { panic!("{:?}", h.app.ui.dialog) };
    assert!(name.starts_with("home (") && name.ends_with("/b)"), "{name}");
    // and so does the toast
    h.step();
    click(&mut h, "button:dialogOk");
    assert!(toast(&h).starts_with("Moved 1 file to “home (") && toast(&h).contains("/b)”"), "{}", toast(&h));
    assert!(b.join("beach.png").is_file(), "moved into the one that was asked about");
    let _ = std::fs::remove_dir_all(&root);
}

/// Answer New Folder on Disk… with `name` inside `parent` (the dialog's own confirm).
fn make_folder(h: &mut Headless, parent: &Path, name: &str) {
    h.app.ui.dialog = Some(crate::state::Dialog::TextPrompt {
        title: "New Folder in “trip”".into(),
        hint: "Folder name (created on disk)".into(),
        value: name.into(),
        command: "folder.create".into(),
        params: json!({"parent": parent.to_string_lossy()}),
        key: "name".into(),
    });
    h.step();
    let r = h.request("ui.dialog.confirm", json!({}), std::time::Duration::from_secs(10));
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..4 {
        h.step();
    }
}

/// The photo count of every Folders row for `dir`.
fn row_counts(h: &mut Headless, dir: &Path) -> Vec<usize> {
    fn count(nodes: &[lightcraft_catalog::FolderNode], dir: &str, out: &mut Vec<usize>) {
        for n in nodes {
            if folder_key(Path::new(&n.path)) == dir {
                out.push(n.count);
            }
            count(&n.children, dir, out);
        }
    }
    let rows = h.app.caches.folder_tree(&h.app.session.catalog);
    let mut counts = Vec::new();
    count(&rows, &folder_key(dir), &mut counts);
    counts
}

#[test]
fn a_folder_made_in_the_sidebar_has_its_row_at_once_and_takes_dropped_photos() {
    let (root, trip, _home) = folders("made");
    let mut h = app(&[(trip.join("beach.png"), false)]);
    let made = root.join("fresh");
    // Given New Folder on Disk… answered with a name
    make_folder(&mut h, &root, "fresh");
    // Then the folder exists and its row is in Folders, with no photo in it, brought into view
    assert!(made.is_dir());
    assert!(folder_row(&h, &made).is_some(), "{:?}", h.app.widgets.iter().filter(|(w, _)| w.starts_with("source:")).collect::<Vec<_>>());
    assert_eq!(row_counts(&mut h, &made), vec![0]);
    assert!(h.app.ui.reveal_folder.is_none(), "the request to show it was taken up");
    // and photos dragged from the grid onto it move there
    let beach = id_of(&h, "beach.png");
    let target = folder_row(&h, &made).expect("the new row stays");
    drop_beach(&mut h, beach, target);
    h.step();
    click(&mut h, "button:dialogOk");
    assert!(made.join("beach.png").is_file() && !trip.join("beach.png").exists(), "moved on disk");
    assert_eq!(row_counts(&mut h, &made), vec![1], "one row, one photo");
}

#[test]
fn making_a_folder_keeps_the_photos_selected_to_move_into_it() {
    let (root, trip, home) = folders("made-selection");
    let mut h = app(&[(trip.join("beach.png"), false), (home.join("garden.png"), false)]);
    let made = root.join("fresh");
    let (beach, garden) = (id_of(&h, "beach.png"), id_of(&h, "garden.png"));
    let (a, b) = (lightcraft_catalog::PhotoId(beach), lightcraft_catalog::PhotoId(garden));
    h.app.session.selection = lightcraft_engine::Selection { ids: vec![a, b], active: Some(b) };
    make_folder(&mut h, &root, "fresh");
    // Then the view and the selection are as they were: Move Selected Photos Here has something to move
    assert_eq!(h.app.session.source, lightcraft_engine::LibrarySource::All);
    assert_eq!(h.app.session.selection.ids.len(), 2);
    let r = h.app.run("photo.moveToFolder", json!({"folder": made.to_string_lossy()})).unwrap();
    assert_eq!(r["moved"], 2, "{r}");
    assert!(made.join("beach.png").is_file() && made.join("garden.png").is_file());
    assert_eq!(row_counts(&mut h, &made), vec![2], "one row, both photos");
}

/// Move Selected Photos Here stays in a folder's menu with nothing selected, grayed out (a click
/// moves nothing), so the menu keeps its shape; once a photo is selected it moves its file there.
#[test]
fn move_selected_photos_here_is_grayed_out_until_photos_are_selected() {
    let (root, trip, home) = folders("menu-move");
    let mut h = app(&[(trip.join("beach.png"), false), (home.join("garden.png"), false)]);
    click(&mut h, &format!("libraryFolderToggle:{}", folder_key(&root)));
    let garden = id_of(&h, "garden.png");
    let menu_item = |h: &mut Headless| {
        let at = folder_row(h, &trip).unwrap().center();
        let r = h.request("ui.click", json!({"x": at.x, "y": at.y, "button": "right"}), std::time::Duration::from_secs(10));
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        h.step();
        let r = h.request("ui.clickWidget", json!({"id": "folderMovePhotosHere"}), std::time::Duration::from_secs(10));
        assert_eq!(r["ok"], true, "listed: {r}");
        h.step();
        h.step();
    };
    h.app.run("library.select", json!({"ids": []})).unwrap();
    h.app.ui.toast = None;
    menu_item(&mut h);
    // an enabled row would try and say "no photos to move"; a grayed-out one says nothing
    assert!(h.app.ui.toast.is_none(), "a grayed-out row does nothing: {}", toast(&h));
    assert!(home.join("garden.png").is_file() && !trip.join("garden.png").exists(), "grayed out: nothing moved");
    // close the menu, then select the photo and open it again
    let r = h.request("ui.key", json!({"key": "Escape"}), std::time::Duration::from_secs(10));
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    h.app.run("library.select", json!({"ids": [garden], "active": garden})).unwrap();
    h.step();
    menu_item(&mut h);
    assert!(trip.join("garden.png").is_file() && !home.join("garden.png").exists(), "the selected photo's file moved");
    let path = h.app.session.catalog.photo(lightcraft_catalog::PhotoId(garden)).map(|p| p.source.clone());
    assert!(
        matches!(&path, Some(lightcraft_catalog::Source::File { path }) if Path::new(path) == trip.join("garden.png")),
        "the library follows the file: {path:?}"
    );
}

/// Local rows of a temporary folder holding `trip` (two photos) and `home`, browsing `trip`:
/// (the folder, `trip`, `home`, the app). The folder's own row starts closed.
fn local(tag: &str) -> (Root, PathBuf, PathBuf, Headless) {
    let (mut root, _, _) = folders(tag);
    // as browsing names it (on macOS the temporary folder is reached through a link)
    root.0 = lightcraft_engine::import::browse_path(&root).unwrap();
    let (trip, home) = (root.join("trip"), root.join("home"));
    std::fs::copy(trip.join("beach.png"), trip.join("dunes.png")).unwrap();
    std::fs::remove_file(home.join("garden.png")).unwrap();
    let place = root.to_string_lossy().to_string();
    let mut h = app_prepared(&[], |app| app.services.local_places = Some(vec![("Shoot".into(), place)]));
    let r = h.request("ui.set", json!({"sidebar": ["local"]}), std::time::Duration::from_secs(10));
    assert_eq!(r["ok"], true, "{r}");
    h.app.run("library.browse", json!({"path": trip.to_string_lossy()})).unwrap();
    // the folder is read off the UI thread: wait for its two photos, then for the grid to draw them
    assert!(h.step_until(std::time::Duration::from_secs(10), |h| h.app.session.catalog.photos().count() >= 2), "browsed");
    for _ in 0..6 {
        h.step();
    }
    (root, trip, home, h)
}

fn local_row(h: &Headless, dir: &Path) -> Option<Rect> {
    widget(h, &format!("source:local:{}", dir.to_string_lossy()))
}

#[test]
fn local_photos_dropped_on_a_local_folder_move_there_and_stay_local() {
    let (_root, trip, home, mut h) = local("local-drop");
    let (beach, dunes) = (id_of(&h, "beach.png"), id_of(&h, "dunes.png"));
    assert!(h.step_until(std::time::Duration::from_secs(10), |h| local_row(h, &home).is_some()), "the tree opens down to the browsed folder");
    h.app.run("library.select", json!({"ids": [beach, dunes], "active": beach})).unwrap();
    h.step();
    let from = widget(&h, &format!("thumb:{beach}")).unwrap().center();
    press(&mut h, from);
    // over the folder they are in: nothing to move
    let here = local_row(&h, &trip).unwrap().center();
    glide(&mut h, from, here);
    assert!(hint(&h).is_some_and(|t| t.starts_with("Already in")), "{:?}", hint(&h));
    let target = local_row(&h, &home).unwrap().center();
    glide(&mut h, here, target);
    assert!(hint(&h).is_some_and(|t| t.starts_with("Move 2 files to “") && t.ends_with("home”")), "{:?}", hint(&h));
    release(&mut h, target);
    assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::MovePhotos { .. })), "{:?}", h.app.ui.dialog);
    assert!(trip.join("beach.png").is_file(), "not before Move");
    h.step();
    click(&mut h, "button:dialogOk");
    assert!(home.join("beach.png").is_file() && home.join("dunes.png").is_file() && !trip.join("beach.png").exists(), "{}", toast(&h));
    assert!(h.app.session.catalog.photos().all(|p| p.local), "nothing was added to My Photos");
    assert!(h.app.session.visible_cloned().is_empty() && h.app.session.selection.ids.is_empty(), "they left the folder on show");
    h.app.run("edit.undo", json!({})).unwrap();
    assert!(trip.join("beach.png").is_file() && trip.join("dunes.png").is_file() && !home.join("beach.png").exists());
}

#[test]
fn a_closed_local_folder_held_under_the_pointer_opens() {
    let (root, _, home, mut h) = local("local-spring");
    let beach = id_of(&h, "beach.png");
    assert!(h.step_until(std::time::Duration::from_secs(10), |h| local_row(h, &home).is_some()));
    // closed by hand, it stays closed until something is held over it
    click(&mut h, &format!("folderToggle:{}", root.to_string_lossy()));
    assert!(local_row(&h, &home).is_none(), "closed");
    let from = widget(&h, &format!("thumb:{beach}")).unwrap().center();
    let row = local_row(&h, &root).unwrap().center();
    press(&mut h, from);
    glide(&mut h, from, row);
    for _ in 0..60 {
        h.step();
    }
    assert!(h.step_until(std::time::Duration::from_secs(10), |h| local_row(h, &home).is_some()), "held over, the folder opened");
    release(&mut h, row);
}

#[test]
fn a_local_folder_with_no_folders_inside_does_not_open_under_the_pointer() {
    let (_root, _, home, mut h) = local("local-leaf");
    let beach = id_of(&h, "beach.png");
    assert!(h.step_until(std::time::Duration::from_secs(10), |h| local_row(h, &home).is_some()));
    let from = widget(&h, &format!("thumb:{beach}")).unwrap().center();
    let row = local_row(&h, &home).unwrap().center();
    press(&mut h, from);
    glide(&mut h, from, row);
    for _ in 0..120 {
        h.step();
    }
    glide(&mut h, row, from);
    release(&mut h, from);
    // a folder made inside it afterwards is not listed: the row was left closed
    let inside = home.join("later");
    std::fs::create_dir(&inside).unwrap();
    assert!(!h.step_until(std::time::Duration::from_secs(4), |h| local_row(h, &inside).is_some()), "the leaf folder was opened");
}

#[test]
fn a_move_made_while_the_folder_is_read_survives_undo_and_redo() {
    let (root, _, home, mut h) = local("local-reading");
    let fresh = root.join("fresh");
    std::fs::create_dir(&fresh).unwrap();
    std::fs::copy(root.join("trip").join("beach.png"), fresh.join("late.png")).unwrap();
    h.app.run("library.browse", json!({"path": fresh.to_string_lossy()})).unwrap();
    let added = |h: &Headless| h.app.session.catalog.photos().any(|p| p.file_name == "late.png");
    assert!(h.step_until(std::time::Duration::from_secs(10), added), "browsed");
    assert!(h.app.import.is_some(), "the read has not ended yet");
    let late = id_of(&h, "late.png");
    h.app.run("photo.moveToFolder", json!({"ids": [late], "folder": home.to_string_lossy()})).unwrap();
    assert!(h.step_until(std::time::Duration::from_secs(10), |h| h.app.import.is_none()), "read");
    let mut steps = 0;
    while added(&h) && steps < 5 {
        h.app.run("edit.undo", json!({})).unwrap();
        steps += 1;
    }
    assert!(fresh.join("late.png").is_file() && !home.join("late.png").exists(), "undone");
    for _ in 0..steps {
        h.app.run("edit.redo", json!({})).unwrap();
    }
    let path = h.app.session.catalog.photo(lightcraft_catalog::PhotoId(late)).map(|p| p.source.clone());
    assert!(
        matches!(&path, Some(lightcraft_catalog::Source::File { path }) if Path::new(path) == home.join("late.png")),
        "the record is redone: {path:?}"
    );
    assert!(home.join("late.png").is_file() && !fresh.join("late.png").exists(), "and the file is where the record says");
}
