//! The full-window import screen driven as a person does: by pointer and keys, on photos in a private temp folder.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};

use super::super::ImportDialog;
use super::settings::ImportSettings;
use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LightcraftApp, Services};
use lightcraft_engine::import::ImportCandidate;

const T: Duration = Duration::from_secs(60);

struct Screen {
    h: Headless,
    dir: PathBuf,
}

impl Screen {
    /// Two folders of photos (three in `card/DCIM/A`, one in `card/DCIM/A/deep`), and the screen open with no source.
    fn new() -> Self {
        Self::sized([1400.0, 900.0])
    }
    fn sized(size: [f32; 2]) -> Self {
        let dir = std::env::temp_dir().join(format!("lc-import-ws-{}-{}", std::process::id(), lightcraft_preview::next_tick()));
        std::fs::create_dir_all(dir.join("card/DCIM/A/deep")).unwrap();
        for (i, name) in ["one", "two", "three", "deep/four"].iter().enumerate() {
            let image = lightcraft_raster::Rgba8 { width: 48, height: 32, data: vec![[i as u8 * 53, 81, 19, 255]; 48 * 32] };
            let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&image), &Default::default()).unwrap();
            std::fs::write(dir.join(format!("card/DCIM/A/{name}.png")), &bytes).unwrap();
        }
        let mut session = lightcraft_engine::Session::new().with_fs();
        session.open_library(dir.join("library"), false).unwrap();
        let mut app = LightcraftApp::new(session, Services::default());
        app.ui.import_full = true;
        app.run("file.addPhotos", json!({})).unwrap();
        let mut h = Headless::new(app, size, 1.0);
        assert!(h.settle(T));
        let mut s = Self { h, dir };
        assert!(s.d().sources.is_empty() && s.d().full);
        s.ask("ui.inspect", json!({}));
        s
    }
    fn source(&self) -> String {
        self.dir.join("card/DCIM/A").to_string_lossy().into_owned()
    }
    /// Show the card's folder.
    fn scan(&mut self) {
        let path = self.source();
        self.ask("engine.execute", json!({"command": "file.addFolder", "params": {"path": path}}));
        self.wait_for_scan();
    }
    fn wait_for_scan(&mut self) {
        let start = std::time::Instant::now();
        while self.h.app.scan.is_some() && start.elapsed() < T {
            self.h.settle(Duration::from_millis(200));
        }
        assert!(self.h.settle(T));
    }
    fn d(&self) -> &ImportDialog {
        let Some(Dialog::Import { opts }) = &self.h.app.ui.dialog else { panic!("the import screen closed") };
        opts
    }
    fn ask(&mut self, method: &str, params: Value) -> Value {
        let r = self.h.request(method, params, T);
        assert_eq!(r["ok"], true, "{method}: {r}");
        assert!(self.h.settle(T));
        r
    }
    fn click(&mut self, id: &str) {
        self.ask("ui.clickWidget", json!({"id": id}));
    }
    fn key(&mut self, key: &str) {
        self.ask("ui.key", json!({"key": key}));
    }
    /// The names of the photos that would be imported.
    fn picked(&self) -> Vec<String> {
        let mut names: Vec<String> = self.d().selected_paths().iter().map(|p| super::source::folder_name(p)).collect();
        names.sort();
        names
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        self.h.app.ui.dialog = None;
        self.h.app.renderer.forget_imports();
        if !std::thread::panicking() {
            self.h.settle(T);
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A folder of a card is copied unless asked otherwise, and "Include subfolders" decides how deep it is read.
#[test]
fn a_card_is_copied_and_subfolders_are_optional() {
    let mut s = Screen::new();
    assert!(!s.d().copy);
    s.scan();
    assert!(s.d().copy && !s.d().move_files, "a card is copied");
    assert_eq!(s.d().candidates.len(), 4);
    s.click("button:importMode-add");
    assert!(!s.d().copy);
    s.click("check:importSubfolders");
    s.wait_for_scan();
    assert_eq!(s.d().candidates.len(), 3, "the folder alone");
    assert!(!s.d().copy, "reading the same folder again keeps the choice made since");
}

/// In the large view the keys choose and go on: P and X decide, Space switches, Escape goes back to the grid.
#[test]
fn photos_are_chosen_from_the_large_view_with_the_keyboard() {
    let mut s = Screen::new();
    s.scan();
    s.click("button:importNone");
    assert!(s.picked().is_empty());
    s.click("import:0");
    assert!(s.picked().is_empty(), "a click looks at a photo, it does not check it");
    s.key("E");
    assert!(s.d().loupe);
    let first = s.d().active.unwrap();
    s.key("P");
    assert!(s.d().checked[first]);
    let second = s.d().active.unwrap();
    assert_ne!(first, second, "deciding goes on to the next photo");
    s.key("X");
    s.key("Space");
    let third = s.d().active.unwrap();
    assert!(s.d().checked[third] && !s.d().checked[second]);
    s.key("ArrowLeft");
    assert_eq!(s.d().active, Some(second));
    assert_eq!(s.picked().len(), 2);
    s.key("Z");
    assert!(s.d().zoomed);
    s.key("Escape");
    assert!(!s.d().loupe, "Escape leaves the large view, not the screen");
    s.key("Escape");
    assert!(s.h.app.ui.dialog.is_none());
}

/// The box of one highlighted photo checks all the highlighted ones, and a photo's own box only itself.
#[test]
fn the_box_works_on_the_highlighted_photos() {
    let mut s = Screen::new();
    s.scan();
    s.click("button:importNone");
    s.click("importCheck:1");
    assert_eq!(s.d().selected_paths().len(), 1);
    s.click("button:importNone");
    s.click("import:0");
    s.ask("ui.key", json!({"key": "A", "cmd": true}));
    assert_eq!(s.d().highlighted.len(), 4);
    s.click("importCheck:2");
    assert_eq!(s.d().selected_paths().len(), 4);
}

/// The photos come in as asked: copied under the subfolder, named from the start number, and the options are kept for
/// the next import without this one's keywords.
#[test]
fn importing_copies_and_remembers_the_options() {
    let mut s = Screen::new();
    s.scan();
    {
        let Some(Dialog::Import { opts }) = &mut s.h.app.ui.dialog else { panic!() };
        opts.destination = s.dir.join("photos").to_string_lossy().into_owned();
        opts.subfolder = "../trip".into();
        opts.organize = "flat".into();
        opts.rename = "x_{seq:3}".into();
        opts.rename_start = 7;
        opts.keywords = "beach".into();
        opts.backup = s.dir.join("backup").to_string_lossy().into_owned();
    }
    s.ask("ui.dialog.confirm", json!({}));
    let start = std::time::Instant::now();
    while s.h.app.import.is_some() && start.elapsed() < T {
        s.h.settle(Duration::from_millis(200));
    }
    let mut names: Vec<String> =
        std::fs::read_dir(s.dir.join("photos/trip")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    assert_eq!(names, ["x_007.png", "x_008.png", "x_009.png", "x_010.png"], "inside the destination, whatever the subfolder says");
    assert_eq!(std::fs::read_dir(s.dir.join("backup/trip")).unwrap().count(), 4, "the backup has the subfolder too");
    assert_eq!(std::fs::read_dir(s.dir.join("card/DCIM/A")).unwrap().count(), 4, "the card is as it was");
    let last = s.h.app.ui.import_last.clone().unwrap();
    assert!(last.copy && last.rename_start == 7 && last.keywords.is_empty() && last.subfolder.is_empty());
    assert_eq!(s.h.app.ui.import_recent, [s.source()]);
    // the same photos again: nothing new
    s.h.app.run("file.addPhotos", json!({})).unwrap();
    s.scan();
    assert_eq!(s.picked().len(), 0);
}

/// Closing the screen stops its scan: nothing opens later on.
#[test]
fn closing_stops_the_scan() {
    let mut s = Screen::new();
    let path = s.source();
    s.h.app.run("file.addFolder", json!({"path": path})).unwrap();
    assert!(s.h.app.scan.is_some());
    s.h.request("ui.dialog.cancel", json!({}), T);
    s.wait_for_scan();
    assert!(s.h.app.scan.is_none() && s.h.app.ui.dialog.is_none() && s.h.app.review_pending.is_none());
}

/// The options kept for the next import give back every one they were made from.
#[test]
fn kept_options_come_back_whole() {
    let mut d = ImportDialog::new(vec![ImportCandidate { path: "a.jpg".into(), ..Default::default() }]);
    d.set_transfer(true, true);
    d.organize = "custom".into();
    d.folder_template = "{date:%Y}/{event}".into();
    d.backup = "/backup".into();
    d.recipe.insert("light.exposure".into(), 0.5);
    let saved: ImportSettings = serde_json::from_value(serde_json::to_value(ImportSettings::of(&d)).unwrap()).unwrap();
    let mut other = ImportDialog::new(d.candidates.to_vec());
    saved.apply(&mut other);
    assert_eq!(ImportSettings::of(&other), ImportSettings::of(&d));
}

/// A window too small for the screen offers the sources first, then reviews the chosen one's photos.
#[test]
fn a_small_window_offers_the_sources_and_then_the_compact_review() {
    let mut s = Screen::sized([760.0, 700.0]);
    let widgets = s.ask("ui.widgets", json!({})).to_string();
    assert!(widgets.contains("importChooseFolder"), "{widgets}");
    s.scan();
    let widgets = s.ask("ui.widgets", json!({})).to_string();
    assert!(!widgets.contains("importChooseFolder"), "{widgets}");
    assert_eq!(s.d().candidates.len(), 4);
}

/// A half-screen window keeps the screen and its large preview; the sources and the options take turns in one column.
#[test]
fn a_narrow_window_keeps_the_large_view_and_switches_its_column() {
    let mut s = Screen::sized([900.0, 990.0]);
    s.scan();
    let has = |s: &mut Screen, id: &str| s.ask("ui.widgets", json!({})).to_string().contains(id);
    assert!(has(&mut s, "importChooseFolder") && !has(&mut s, "importNames"));
    s.click("button:importColumn-options");
    assert!(!has(&mut s, "importChooseFolder") && has(&mut s, "importNames"));
    s.key("E");
    assert!(s.d().loupe && has(&mut s, "check:importThis"));
}

/// The screen is a choice: importing opens the compact review until the screen is asked for, from there or in Settings.
#[test]
fn the_compact_review_and_the_screen_lead_to_each_other() {
    let mut s = Screen::new();
    s.scan();
    s.click("button:importCompact");
    assert!(!s.d().full && !s.h.app.ui.import_full);
    s.click("button:importFull");
    assert!(s.d().full && s.h.app.ui.import_full && s.d().candidates.len() == 4);
}

/// A scan started while another dialog is open goes as deep as the screen it ends in says: nothing from a subfolder is
/// listed under "Include subfolders" switched off.
#[test]
fn a_scan_behind_another_dialog_keeps_the_subfolder_choice() {
    for deep in [false, true] {
        let mut s = Screen::new();
        s.h.app.ui.import_last = Some(ImportSettings { subfolders: Some(deep), ..Default::default() });
        s.h.app.ui.dialog = Some(Dialog::Print);
        let path = s.source();
        s.h.app.run("file.addFolder", json!({"path": path})).unwrap();
        // (what the options say when the scan ends does not change what it scanned)
        s.h.app.ui.import_last = Some(ImportSettings { subfolders: Some(!deep), ..Default::default() });
        s.wait_for_scan();
        s.h.app.ui.dialog = None;
        assert!(s.h.settle(T));
        assert!(s.d().full);
        assert_eq!((s.d().candidates.len(), s.d().subfolders), (if deep { 4 } else { 3 }, Some(deep)));
    }
}

/// Going to the compact review while the scan runs keeps its photos: they appear there.
#[test]
fn the_compact_review_gets_the_photos_of_a_running_scan() {
    let mut s = Screen::new();
    let path = s.source();
    s.h.app.run("file.addFolder", json!({"path": path})).unwrap();
    assert!(s.h.app.scan.is_some());
    {
        let Some(Dialog::Import { opts }) = &mut s.h.app.ui.dialog else { panic!() };
        opts.full = false;
    }
    s.wait_for_scan();
    assert!(!s.d().full && s.d().candidates.len() == 4);
}

/// An import asked for into an album goes there, also when the open screen had another one chosen.
#[test]
fn the_album_asked_for_replaces_the_one_chosen() {
    let mut s = Screen::new();
    let mut album = |name: &str| s.h.app.session.execute("album.create", &json!({"name": name})).unwrap()["id"].as_u64().unwrap();
    let (a, b) = (album("A"), album("B"));
    let path = s.source();
    s.h.app.run("file.addFolder", json!({"path": path, "album": a})).unwrap();
    s.wait_for_scan();
    assert_eq!(s.d().album, Some(a));
    s.h.app.run("file.addFolder", json!({"path": path, "album": b})).unwrap();
    s.wait_for_scan();
    assert_eq!(s.d().album, Some(b));
    s.h.app.run("file.addFolder", json!({"path": path})).unwrap();
    s.wait_for_scan();
    assert_eq!(s.d().album, Some(b), "no album asked for: the choice stays");
}

/// What the import was asked for with is where the screen starts: the album or the copying undone while the photos are
/// still being read stays undone.
#[test]
fn a_choice_made_during_the_scan_stays() {
    let mut s = Screen::new();
    let mut album = |name: &str| s.h.app.session.execute("album.create", &json!({"name": name})).unwrap()["id"].as_u64().unwrap();
    let (a, b) = (album("A"), album("B"));
    let path = s.source();
    for (chosen, new_name) in [(None, None), (Some(b), None), (None, Some("Trip"))] {
        s.h.app.run("file.addFromDevice", json!({"path": path, "album": a})).unwrap();
        assert!(s.d().album == Some(a) && s.d().copy, "asked for at once");
        {
            let Some(Dialog::Import { opts }) = &mut s.h.app.ui.dialog else { panic!() };
            (opts.album, opts.new_album) = (chosen, new_name.map(Into::into));
            opts.set_transfer(false, false);
        }
        s.wait_for_scan();
        assert_eq!((s.d().album, s.d().new_album.as_deref(), s.d().copy), (chosen, new_name, false));
        assert_eq!(s.d().candidates.len(), 4);
    }
}

/// A camera's staged photos show in the open screen as ones to move, and neither the moving nor their temporary folder
/// is kept for the next import.
#[test]
fn a_cameras_staged_photos_are_moved_and_that_is_not_kept() {
    let mut s = Screen::new();
    let album = s.h.app.session.execute("album.create", &json!({"name": "A"})).unwrap()["id"].as_u64().unwrap();
    let (folder, files) = (s.source(), vec![s.dir.join("card/DCIM/A/one.png").to_string_lossy().into_owned()]);
    crate::import::open_staged(&mut s.h.app, files, folder.clone(), Some(album)).unwrap();
    assert_eq!(s.d().sources, [folder.as_str()]);
    s.wait_for_scan();
    assert_eq!((s.d().candidates.len(), s.d().album), (1, Some(album)));
    assert_eq!(s.d().sources, [folder.as_str()]);
    assert!(s.d().copy && s.d().move_files);
    let staged = ImportDialog { staged: true, ..s.d().clone() };
    super::settings::remember(&mut s.h.app, &staged);
    let last = s.h.app.ui.import_last.clone().unwrap();
    assert!(last.copy && !last.move_files && s.h.app.ui.import_recent.is_empty());
    // another source after them is copied, not moved
    if let Some(Dialog::Import { opts }) = &mut s.h.app.ui.dialog {
        **opts = staged;
    }
    s.scan();
    assert!(s.d().copy && !s.d().move_files && !s.d().staged);
}

/// A camera that isn't a disk has no folder: no source is on it.
#[test]
fn nothing_is_on_a_camera_without_a_folder() {
    let device = |root: &str, camera: Option<&str>| lightcraft_engine::devices::Device {
        name: "X".into(),
        path: root.into(),
        root: root.into(),
        camera: camera.map(Into::into),
    };
    let photo = std::path::Path::new("/media/card/DCIM/a.jpg");
    assert!(super::source::on_device(photo, &device("/media/card", None)));
    assert!(!super::source::on_device(photo, &device("", Some("usb"))));
}

/// End goes to the last photo and Home to the first, also before any photo was looked at.
#[test]
fn end_and_home_work_without_an_active_photo() {
    let order = [4, 2, 7];
    for (by, to) in [(isize::MAX, 7), (isize::MIN, 4), (1, 4)] {
        let mut d = ImportDialog::default();
        super::grid::step(&mut d, &order, by);
        assert_eq!(d.active, Some(to));
    }
}

/// Photos of another scan are grouped under their own folders, also when as many were found and the first is the same.
#[test]
fn a_new_scan_is_grouped_by_its_own_folders() {
    let mut s = Screen::new();
    s.scan();
    s.click("button:importMode-add");
    {
        let Some(Dialog::Import { opts }) = &mut s.h.app.ui.dialog else { panic!() };
        opts.filter = "folders".into();
    }
    assert!(s.h.settle(T));
    let a = s.dir.join("card/DCIM/A");
    std::fs::rename(a.join("deep"), a.join("moved")).unwrap();
    // (the scan ends before another frame is drawn: none in between shows an empty list)
    let (path, ctx, start) = (s.source(), s.h.view.ctx.clone(), std::time::Instant::now());
    s.h.app.run("file.addFolder", json!({"path": path})).unwrap();
    while s.h.app.scan.is_some() && start.elapsed() < T {
        crate::import::poll_scan(&mut s.h.app, &ctx);
        std::thread::sleep(Duration::from_millis(5));
    }
    s.ask("ui.widgets", json!({}));
    let kept = s.h.view.ctx.data(|m| m.get_temp::<(u64, std::sync::Arc<Vec<String>>)>(egui::Id::unique("import-ws-folders"))).unwrap().1;
    assert!(kept.iter().any(|f| f.ends_with("moved")) && !kept.iter().any(|f| f.ends_with("deep")), "{kept:?}");
}

/// The first click in the large view zooms in on the point clicked, not on the middle.
#[test]
fn a_click_zooms_in_where_it_was_made() {
    let mut s = Screen::new();
    let image = lightcraft_raster::Rgba8 { width: 3000, height: 2000, data: vec![[90, 81, 19, 255]; 3000 * 2000] };
    let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&image), &Default::default()).unwrap();
    let dir = s.dir.join("large");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("large.png"), bytes).unwrap();
    s.h.app.run("file.addFolder", json!({"path": dir.to_string_lossy()})).unwrap();
    s.wait_for_scan();
    s.key("E");
    assert!(s.h.settle(T));
    s.ask("ui.clickWidget", json!({"id": "import:loupe", "fx": 0.35, "fy": 0.5}));
    assert!(s.d().zoomed);
    let focus = s.h.view.ctx.data(|m| m.get_temp::<egui::Vec2>(egui::Id::unique("import-ws-zoom-focus"))).unwrap();
    assert!((0.3..0.4).contains(&focus.x), "{focus:?}");
}

/// Escape closes the compact review a shrunk window shows, though the large view was open before.
#[test]
fn escape_closes_the_compact_review_of_a_shrunk_window() {
    let mut s = Screen::sized([760.0, 700.0]);
    s.scan();
    {
        let Some(Dialog::Import { opts }) = &mut s.h.app.ui.dialog else { panic!() };
        opts.loupe = true;
    }
    s.key("Escape");
    assert!(s.h.app.ui.dialog.is_none());
}

/// A folder dialog the screen opened is forgotten with it, cancelled or confirmed: its answer changes no screen opened
/// later.
#[test]
fn closing_forgets_the_folder_dialog_it_opened() {
    for confirm in [false, true] {
        let mut s = Screen::new();
        s.scan();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut rx = Some(rx);
        s.h.app.services.picker = Some(Box::new(move |_| rx.take().ok_or_else(|| "asked twice".into())));
        s.click("button:importChooseFolder");
        assert_eq!(s.h.app.pending_picks.len(), 1);
        s.h.request(if confirm { "ui.dialog.confirm" } else { "ui.dialog.cancel" }, json!({}), T);
        assert!(s.h.app.ui.dialog.is_none() && s.h.app.pending_picks.is_empty());
        let start = std::time::Instant::now();
        while s.h.app.import.is_some() && start.elapsed() < T {
            s.h.settle(Duration::from_millis(200));
        }
        s.h.app.run("file.addPhotos", json!({})).unwrap();
        let _ = tx.send(vec![s.source()]);
        assert!(s.h.settle(T));
        assert!(s.d().sources.is_empty() && s.h.app.scan.is_none());
    }
}

/// What a scan had to leave out unexamined is said, not passed over.
#[test]
fn entries_left_out_unexamined_are_said() {
    let d = ImportDialog { unexamined: 2, ..Default::default() };
    assert_eq!(crate::import::scan_note(&d).as_deref(), Some("2 items could not be examined"));
}

/// A folder that can't be listed says so instead of looking empty.
#[test]
fn an_unreadable_folder_is_not_an_empty_one() {
    let s = Screen::new();
    let a = super::source::folders_in(&s.source());
    assert!(!a.unreadable && a.folders.len() == 1);
    assert!(super::source::folders_in(&s.dir.join("gone").to_string_lossy()).unreadable);
}

/// Given a graphics card that takes textures of at most 2048 pixels a side (egui_glow stops the program on a bigger
/// one), when a 3000 × 2000 photo is shown in a large view wider than that, fitted and zoomed, then no preview is
/// larger than the card takes, and the zoom still shows it at that size.
#[test]
fn the_large_view_asks_for_no_more_than_the_graphics_card_takes() {
    let mut s = Screen::sized([2600.0, 1500.0]);
    s.h.max_texture_side = 2048;
    let image = lightcraft_raster::Rgba8 { width: 3000, height: 2000, data: vec![[90, 81, 19, 255]; 3000 * 2000] };
    let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&image), &Default::default()).unwrap();
    let dir = s.dir.join("large");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("large.png"), bytes).unwrap();
    s.h.app.run("file.addFolder", json!({"path": dir.to_string_lossy()})).unwrap();
    s.wait_for_scan();
    s.key("E");
    for zoom in [false, true] {
        if zoom {
            s.key("Z");
        }
        assert_eq!(s.d().zoomed, zoom);
        assert!(s.h.settle(T));
        let largest = |s: &Screen| s.h.app.renderer.textures.get(&crate::render::Slot::Import(0)).map(|t| t.size);
        let start = std::time::Instant::now();
        while largest(&s).is_none_or(|[w, _]| w < 2048) && start.elapsed() < T {
            s.h.settle(Duration::from_millis(100));
        }
        for (slot, t) in &s.h.app.renderer.textures {
            assert!(t.size[0] <= 2048 && t.size[1] <= 2048, "zoomed {zoom}, {slot:?}: {:?}", t.size);
        }
        assert_eq!(largest(&s).map(|[w, _]| w), Some(2048), "zoomed {zoom}: the largest the card takes");
    }
}

/// Given a camera's staged photos, moved as they come, when a folder of the computer is chosen beside them, then
/// everything is copied: Move would take that folder's originals away too.
#[test]
fn staged_photos_beside_another_folder_are_copied() {
    let mut s = Screen::new();
    let camera = format!("test-{}-{}", std::process::id(), lightcraft_preview::next_tick());
    let staging = lightcraft_engine::camera_import::staging_dir(&camera).unwrap();
    std::fs::create_dir_all(&staging).unwrap();
    std::fs::copy(s.dir.join("card/DCIM/A/one.png"), staging.join("one.png")).unwrap();
    let staged = staging.to_string_lossy().into_owned();
    let choose = |s: &mut Screen, sources: Vec<String>| {
        let mut d = s.d().clone();
        super::choose(&mut s.h.app, &mut d, sources).unwrap();
        s.h.app.ui.dialog = Some(Dialog::Import { opts: Box::new(d) });
        s.wait_for_scan();
    };
    choose(&mut s, vec![staged.clone()]);
    let moved = (s.d().copy, s.d().move_files, s.d().staged);
    let local = s.dir.join("card/DCIM/A/deep").to_string_lossy().into_owned();
    choose(&mut s, vec![staged, local]);
    let mixed = (s.d().copy, s.d().move_files, s.d().candidates.len());
    let _ = std::fs::remove_dir_all(&staging);
    assert_eq!(moved, (true, true, true), "the staged photos alone are moved");
    assert_eq!(mixed, (true, false, 2), "with a folder of the computer beside them, copied");
}

/// A photo left out stays out when the sources are read again: with "Include subfolders" switched, and with another
/// folder added beside them.
#[test]
fn a_photo_left_out_stays_out_when_the_sources_are_read_again() {
    let mut s = Screen::new();
    s.scan();
    let two = s.d().candidates.iter().position(|c| c.name == "two.png").unwrap();
    if let Some(Dialog::Import { opts }) = &mut s.h.app.ui.dialog {
        opts.checked[two] = false;
    }
    assert_eq!(s.picked(), ["four.png", "one.png", "three.png"]);
    s.click("check:importSubfolders");
    s.wait_for_scan();
    assert_eq!(s.picked(), ["one.png", "three.png"], "only the folder itself, and two.png still out");
    let other = s.dir.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let image = lightcraft_raster::Rgba8 { width: 48, height: 32, data: vec![[7, 200, 140, 255]; 48 * 32] };
    let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&image), &Default::default()).unwrap();
    std::fs::write(other.join("five.png"), bytes).unwrap();
    let (mut d, sources) = (s.d().clone(), vec![s.source(), other.to_string_lossy().into_owned()]);
    super::choose(&mut s.h.app, &mut d, sources).unwrap();
    s.h.app.ui.dialog = Some(Dialog::Import { opts: Box::new(d) });
    s.wait_for_scan();
    assert_eq!(s.d().candidates.len(), 4);
    assert_eq!(s.picked(), ["five.png", "one.png", "three.png"], "the new photo is in, two.png still out");
}

/// A photo restored from Recently Deleted keeps its file where it is: the folders the import fills don't count it.
#[test]
fn photos_restored_from_recently_deleted_fill_no_folder() {
    let candidates = vec![
        ImportCandidate { path: "/a.png".into(), duplicate: Some("content".into()), existing: Some(1), ..Default::default() },
        ImportCandidate { path: "/b.png".into(), ..Default::default() },
    ];
    let mut d = ImportDialog::new(candidates);
    d.set_trashed(vec![true, false]);
    let folders = ["2026/12".to_owned(), "2026/12".to_owned()];
    for (choice, n) in [("restore", 1), ("fresh", 2)] {
        d.set_on_deleted(choice);
        d.checked = vec![true, true];
        assert!(d.importable(0), "{choice}");
        assert_eq!(super::options::filled(&d, &folders).get("2026/12").copied(), Some(n), "{choice}");
    }
}

/// A card in the computer running the tests is not theirs: the screen opens on the one a test connects.
#[test]
fn the_screen_opens_on_a_connected_card() {
    let s = Screen::new();
    let card = s.dir.join("card").to_string_lossy().into_owned();
    super::TEST_DEVICES.with(|d| {
        *d.borrow_mut() = vec![lightcraft_engine::devices::Device { name: "Card".into(), path: card.clone(), root: card.clone(), camera: None }];
    });
    let mut h = s;
    h.h.app.ui.dialog = None;
    h.h.settle(T);
    let opened = super::open(&mut h.h.app, None);
    super::TEST_DEVICES.with(|d| d.borrow_mut().clear());
    opened.unwrap();
    assert_eq!(h.d().sources, [card]);
}

/// A folder of the tree opens and closes from the keyboard: its arrow is a Tab stop of its own, and Space on it opens
/// the folder and closes it again.
#[test]
fn a_folder_opens_and_closes_from_the_keyboard() {
    let Some(home) = lightcraft_engine::library::home_folder().map(|h| h.to_string_lossy().into_owned()) else { return };
    let mut s = Screen::new();
    let arrow = egui::Id::unique(("import-source-arrow", format!("importFolder:{home}").as_str()));
    let open = |s: &Screen| {
        s.h.view
            .ctx
            .data(|m| m.get_temp::<std::collections::BTreeSet<String>>(egui::Id::unique(("importFolder", "open-folders"))))
            .unwrap_or_default()
    };
    assert!(craft::ui::runtime::focus::request(&s.h.view.ctx, craft::ui::runtime::focus::FocusTarget::Id(arrow)));
    assert!(s.h.settle(T));
    assert_eq!(s.h.view.ctx.memory(|m| m.focused()), Some(arrow));
    s.key("Space");
    assert!(open(&s).contains(&home), "Space opens it");
    s.key("Space");
    assert!(!open(&s).contains(&home), "and closes it");
}
