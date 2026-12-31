//! Option-click (Alt-click) on a sidebar tree row's triangle opens or folds the row and every row
//! inside it, also the rows that are not drawn yet because a row above them is folded.
use std::time::Duration;

use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use lightcraft_engine::Session;
use lightcraft_ui_egui::headless::{Headless, HeadlessView};
use lightcraft_ui_egui::{LightcraftApp, Services};
use serde_json::{Value, json};

const T: Duration = Duration::from_secs(30);

/// Settled, and the files of the photos checked: these photos have none, and the Missing Photos row that the check
/// adds moves every row below it, also in the middle of a click.
fn settle(h: &mut Headless) {
    assert!(h.settle_with_file_checks(Duration::from_secs(120)));
}

fn start(session: Session) -> Headless {
    let mut h = Headless::new(LightcraftApp::new(session, Services { png: None, ..Default::default() }), [1400.0, 1400.0], 1.0);
    let r = h.request("ui.set", json!({"view": "photoGrid", "leftPanel": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    settle(&mut h);
    h
}

fn frames(h: &mut Headless) {
    for _ in 0..3 {
        h.step();
    }
}

/// `engine.execute` of `command`, tried again while a Local folder's listing, started on a worker
/// by the command, has not landed (the command never reads the disk itself).
fn execute(h: &mut Headless, command: &str, params: Value) -> Value {
    for _ in 0..200 {
        let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
        if r["ok"] != false || !r["error"].as_str().is_some_and(|e| e.ends_with("` is still being listed in Local; try again in a moment")) {
            return r;
        }
        frames(h);
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("{command} {params}: the listing never landed");
}

fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

/// A click on the widget `id`, with Option (Alt) held or not.
fn click(h: &mut Headless, id: &str, alt: bool) {
    let r = h.request("ui.clickWidget", json!({"id": id, "alt": alt}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    frames(h);
}

fn make(h: &mut Headless, params: Value) -> u64 {
    let id = h.app.session.execute("album.create", &params).unwrap()["id"].as_u64().unwrap();
    frames(h);
    id
}

/// Photos at `paths`, each with its keywords and capture time.
fn library(photos: &[(&str, &[&str], &str)]) -> Session {
    let mut s = Session::new();
    for (i, (path, keywords, taken)) in photos.iter().enumerate() {
        let name = path.rsplit('/').next().unwrap();
        let mut p = Photo::new(PhotoId(i as u64 + 1), Source::File { path: (*path).into() }, name, "JPEG", 60, 40, "2026-03-01T00:00:00");
        p.captured = Some((*taken).to_string());
        p.meta.keywords = keywords.iter().map(|k| (*k).to_string()).collect();
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    s
}

fn toggle(kind: &str, id: impl std::fmt::Display) -> String {
    format!("{kind}Toggle:{id}")
}

/// Given folders of albums three deep, when the outer folder's triangle is clicked with Option,
/// then it and the folders inside it fold together, and an Option-click opens them all again,
/// though the inner folders were not drawn while the outer one was folded.
#[test]
fn option_click_folds_and_opens_a_branch_of_album_folders() {
    let mut h = start(Session::new());
    let trips = make(&mut h, json!({"name": "Trips", "folder": true}));
    let europe = make(&mut h, json!({"name": "Europe", "folder": true, "parent": trips}));
    let france = make(&mut h, json!({"name": "France", "folder": true, "parent": europe}));
    let best = make(&mut h, json!({"name": "Best", "parent": france}));
    let other = make(&mut h, json!({"name": "Other", "folder": true}));
    let kept = make(&mut h, json!({"name": "Kept", "parent": other}));
    let (best_row, kept_row) = (format!("source:album:{best}"), format!("source:album:{kept}"));
    assert!(has(&h, &best_row), "folders start open");

    click(&mut h, &toggle("album", trips), true);
    assert!(!has(&h, &format!("source:folder:{europe}")) && !has(&h, &best_row), "the branch is folded");
    assert!(has(&h, &kept_row), "a folder beside it is not");

    // a plain click opens the one row: the folders inside it stay folded
    click(&mut h, &toggle("album", trips), false);
    assert!(has(&h, &format!("source:folder:{europe}")), "Trips is open");
    assert!(!has(&h, &format!("source:folder:{france}")) && !has(&h, &best_row), "Europe stays folded");

    // fold it by hand, and Option-click it open: the folders that were never drawn open too
    click(&mut h, &toggle("album", trips), false);
    click(&mut h, &toggle("album", trips), true);
    assert!(has(&h, &best_row), "Europe and France are open");

    // what is said of a row afterwards holds for that row alone
    click(&mut h, &toggle("album", trips), true);
    click(&mut h, &toggle("album", trips), false);
    click(&mut h, &toggle("album", europe), false);
    assert!(has(&h, &format!("source:folder:{france}")) && !has(&h, &best_row), "Europe is open, France stays folded");

    // a folder made inside a branch that was folded this way follows it: folded
    click(&mut h, &toggle("album", trips), true);
    click(&mut h, &toggle("album", trips), false);
    let africa = make(&mut h, json!({"name": "Africa", "folder": true, "parent": trips}));
    let kenya = make(&mut h, json!({"name": "Kenya", "parent": africa}));
    assert!(has(&h, &format!("source:folder:{africa}")) && !has(&h, &format!("source:album:{kenya}")), "Africa is folded, as the branch was left");
}

/// Given the Folders and Keywords trees and By Date, when a top row's triangle is clicked with
/// Option, then everything inside it opens, and an Option-click folds it again.
#[test]
fn option_click_opens_and_folds_folders_keywords_and_dates() {
    let mut h = start(library(&[
        ("/lc-branch/a/b/c/one.jpg", &["Places|Europe|France"], "2026-01-05T10:00:00"),
        ("/lc-branch/a/b/two.jpg", &["Places|Europe|Spain"], "2026-01-06T10:00:00"),
        ("/lc-branch/a/three.jpg", &["Places|Asia"], "2026-02-07T10:00:00"),
    ]));
    // Keywords
    assert!(has(&h, "source:keyword:Places") && !has(&h, "source:keyword:Places|Europe"), "keywords start folded");
    click(&mut h, &toggle("keyword", "Places"), true);
    assert!(has(&h, "source:keyword:Places|Europe|France"), "Places opens with the keywords inside it");
    click(&mut h, &toggle("keyword", "Places"), true);
    assert!(!has(&h, "source:keyword:Places|Europe"), "and folds");
    click(&mut h, &toggle("keyword", "Places"), false);
    assert!(has(&h, "source:keyword:Places|Europe") && !has(&h, "source:keyword:Places|Europe|France"), "a plain click opens one row");
    // By Date
    assert!(has(&h, "source:date:2026") && !has(&h, "source:date:2026-01"), "dates start folded");
    click(&mut h, &toggle("date", "2026"), true);
    assert!(has(&h, "source:date:2026-01") && has(&h, "source:date:2026-01-05") && has(&h, "source:date:2026-02-07"), "the months and their days");
    click(&mut h, &toggle("date", "2026"), true);
    assert!(!has(&h, "source:date:2026-01"));
    // Folders: This Computer, down to the last folder
    let top = toggle("libraryFolder", "/");
    let (below, deepest) = ("source:libfolder:/lc-branch", "source:libfolder:/lc-branch/a/b/c");
    assert!(has(&h, below) && !has(&h, deepest), "This Computer starts open, the folders in it as they begin");
    click(&mut h, &top, true);
    assert!(!has(&h, below), "folded with everything in it");
    click(&mut h, &top, true);
    assert!(has(&h, deepest), "opens down to the last folder, which was not drawn");
}

/// Given a folder on disk in Local with folders inside it, when its triangle is clicked with
/// Option, then opening opens the one folder (a disk's folders are read as they are opened), and
/// folding folds everything inside it.
#[test]
fn option_click_in_local_folds_everything_and_opens_one_row() {
    let root = std::env::temp_dir().join(format!("lc-branch-local-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("a").join("b")).unwrap();
    let path = root.to_string_lossy().to_string();
    let mut h = start(Session::new());
    h.app.run("local.addRoot", json!({"path": path})).unwrap();
    frames(&mut h);
    let sub = |name: &str| std::path::Path::new(&path).join(name).to_string_lossy().to_string();
    let (a_path, b_path) = (sub("a"), std::path::Path::new(&sub("a")).join("b").to_string_lossy().to_string());
    let (a, b) = (format!("source:local:{a_path}"), format!("source:local:{b_path}"));
    let root_toggle = toggle("folder", &path);
    assert!(has(&h, &root_toggle), "the folder is listed in Local");
    click(&mut h, &root_toggle, true);
    assert!(h.step_until(T, |h| has(h, &a)), "Option opens the folder");
    // (the folders inside it are listed on a worker: wait for them before saying one is missing)
    h.settle(T);
    frames(&mut h);
    assert!(!has(&h, &b), "and no more than that");
    click(&mut h, &toggle("folder", &a_path), false);
    assert!(h.step_until(T, |h| has(h, &b)), "a plain click opens the one below");
    click(&mut h, &root_toggle, true);
    assert!(!has(&h, &a), "Option folds it");
    click(&mut h, &root_toggle, false);
    assert!(has(&h, &a) && !has(&h, &b), "and what was inside it is folded too");
    let _ = std::fs::remove_dir_all(&root);
}

fn press_key(h: &mut Headless, key: &str, mods: &[&str]) {
    let mut params = serde_json::Map::new();
    params.insert("key".into(), json!(key));
    for &m in mods {
        params.insert(m.into(), json!(true));
    }
    let r = h.request("ui.key", serde_json::Value::Object(params), T);
    assert_eq!(r["ok"], true, "{key} {mods:?}: {r}");
    frames(h);
}

#[test]
fn folder_shortcut_keeps_other_shortcuts_in_the_same_input_batch() {
    let mut h = start(library(&[("/2026/01/RAW/one.jpg", &[], "2026-01-05T10:00:00"), ("/2026/02/two.jpg", &[], "2026-02-01T10:00:00")]));
    click(&mut h, "source:libfolder:/2026", false);
    let raw = "source:libfolder:/2026/01/RAW";
    assert!(!has(&h, raw), "the nested folder starts collapsed");
    let clipping = h.app.ui.show_clipping;

    let command = egui::Modifiers::COMMAND | if h.view.ctx.os().is_mac() { egui::Modifiers::MAC_CMD } else { egui::Modifiers::CTRL };
    for pressed in [true, false] {
        for (key, modifiers) in [(egui::Key::ArrowRight, command), (egui::Key::J, egui::Modifiers::NONE)] {
            h.app.synthetic.push(egui::Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers });
        }
    }
    frames(&mut h);
    assert!(has(&h, raw), "the captured arrow expands the branch");
    assert_ne!(h.app.ui.show_clipping, clipping, "J also toggles clipping");

    for (keys, expected_open) in [([egui::Key::ArrowLeft, egui::Key::ArrowRight], true), ([egui::Key::ArrowRight, egui::Key::ArrowLeft], false)] {
        for pressed in [true, false] {
            for key in keys {
                h.app.synthetic.push(egui::Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers: command });
            }
        }
        frames(&mut h);
        assert_eq!(has(&h, raw), expected_open, "both chords must run in input order");
    }
    for (shortcut, rebound_modifiers) in [("J", egui::Modifiers::NONE), ("Shift+J", egui::Modifiers::SHIFT)] {
        h.app.run("app.setShortcut", json!({"id": "folder.expandAll", "shortcut": shortcut})).unwrap();
        for pressed in [true, false] {
            for (key, modifiers) in [(egui::Key::ArrowLeft, command), (egui::Key::J, rebound_modifiers)] {
                h.app.synthetic.push(egui::Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers });
            }
        }
        frames(&mut h);
        assert!(has(&h, raw), "{shortcut} runs after the preceding collapse command");
    }
}

#[test]
fn folder_shortcut_runs_before_later_navigation_and_panel_shortcut() {
    for host_input in [true, false] {
        let mut h = start(library(&[("/2025/01/RAW/one.jpg", &[], "2025-01-05T10:00:00"), ("/2026/01/RAW/two.jpg", &[], "2026-01-05T10:00:00")]));
        click(&mut h, "source:libfolder:/2025", false);
        let first_child = "source:libfolder:/2025/01";
        let first_raw = "source:libfolder:/2025/01/RAW";
        let other_child = "source:libfolder:/2026/01";
        // A single-child folder may already be open after the library starts. Make both
        // branches closed while keeping keyboard focus on the first.
        for path in ["/2025", "/2026"] {
            h.app.run("folder.collapseAll", json!({"path": path, "kind": "libraryFolder"})).unwrap();
        }
        frames(&mut h);
        assert!(!has(&h, first_child) && !has(&h, other_child), "both branches start closed (host input: {host_input})");
        let command = egui::Modifiers::COMMAND | if h.view.ctx.os().is_mac() { egui::Modifiers::MAC_CMD } else { egui::Modifiers::CTRL };
        let mut events = Vec::new();
        for pressed in [true, false] {
            for (key, modifiers) in [
                (egui::Key::ArrowRight, command),
                (egui::Key::ArrowDown, egui::Modifiers::NONE),
                (egui::Key::ArrowLeft, command),
                (egui::Key::F7, egui::Modifiers::NONE),
            ] {
                events.push(egui::Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers });
            }
        }
        if host_input {
            let mut raw = HeadlessView::raw_input(h.size, h.pixels_per_point, h.time(), events);
            h.app.raw_input_hook(&h.view.ctx, &mut raw);
            h.view.run(raw, |ui| {
                h.app.logic(ui.ctx());
                h.app.ui(ui);
            });
        } else {
            h.app.synthetic.extend(events);
        }
        assert!(h.step_until(T, |h| !h.app.ui.left_panel), "the later shortcut hides the panel");
        press_key(&mut h, "F7", &[]);
        assert!(has(&h, first_child), "Right expanded the original lead before Down reached its child");
        assert!(!has(&h, first_raw), "Left then collapsed the newly focused child");
        assert!(!has(&h, other_child), "the other branch was never opened (host input: {host_input})");
    }
}

#[test]
fn headless_settle_drains_a_long_host_shortcut_batch() {
    let mut h = start(library(&[("/2025/01/one.jpg", &[], "2025-01-05T10:00:00"), ("/2025/02/two.jpg", &[], "2025-02-01T10:00:00")]));
    click(&mut h, "source:libfolder:/2025", false);
    assert!(h.settle(T));
    let command = egui::Modifiers::COMMAND | if h.view.ctx.os().is_mac() { egui::Modifiers::MAC_CMD } else { egui::Modifiers::CTRL };
    let mut events = Vec::new();
    for index in 0..18 {
        let key = if index % 2 == 0 { egui::Key::ArrowRight } else { egui::Key::ArrowLeft };
        for pressed in [true, false] {
            events.push(egui::Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers: command });
        }
    }
    for pressed in [true, false] {
        events.push(egui::Event::Key {
            key: egui::Key::F7,
            physical_key: Some(egui::Key::F7),
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
    }
    let mut raw = HeadlessView::raw_input(h.size, h.pixels_per_point, h.time(), events);
    h.app.raw_input_hook(&h.view.ctx, &mut raw);
    h.view.run(raw, |ui| {
        h.app.logic(ui.ctx());
        h.app.ui(ui);
    });
    assert!(h.settle(T), "all queued host input can settle");
    assert!(!h.app.ui.left_panel, "the last shortcut ran before settle returned");
}

#[test]
fn folder_shortcut_can_expand_after_an_earlier_shortcut_reveals_the_panel() {
    let mut h = start(library(&[("/2025/01/one.jpg", &[], "2025-01-05T10:00:00"), ("/2025/02/two.jpg", &[], "2025-02-01T10:00:00")]));
    click(&mut h, "source:libfolder:/2025", false);
    h.app.run("folder.collapseAll", json!({"path": "/2025", "kind": "libraryFolder"})).unwrap();
    let child = "source:libfolder:/2025/01";
    frames(&mut h);
    assert!(!has(&h, child), "the branch starts closed");
    press_key(&mut h, "F7", &[]);
    assert!(!h.app.ui.left_panel, "the Library sidebar starts hidden");

    let command = egui::Modifiers::COMMAND | if h.view.ctx.os().is_mac() { egui::Modifiers::MAC_CMD } else { egui::Modifiers::CTRL };
    for pressed in [true, false] {
        for (key, modifiers) in [(egui::Key::F7, egui::Modifiers::NONE), (egui::Key::ArrowRight, command)] {
            h.app.synthetic.push(egui::Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers });
        }
    }
    h.step();
    assert!(h.app.ui.left_panel, "F7 reveals the Library first");
    assert!(!has(&h, child), "the newly revealed branch is still closed");
    frames(&mut h);
    assert!(has(&h, child), "the later chord expands the selected folder after the reveal");
}

/// Selecting a folder in the Library pane and pressing Ctrl/Cmd+Right expands the folder and
/// every nested subfolder; Ctrl/Cmd+Left collapses the folder and all nested subfolders, leaving
/// unmodified Right Arrow to expand only one level (#3629).
#[test]
fn cmd_arrows_expand_and_collapse_all_subfolders_in_folders_and_local() {
    let mut h = start(library(&[
        ("/2026/01/RAW/one.jpg", &[], "2026-01-05T10:00:00"),
        ("/2026/01/Selects/two.jpg", &[], "2026-01-06T10:00:00"),
        ("/2026/02/Exports/three.jpg", &[], "2026-02-07T10:00:00"),
        ("/2025/01/four.jpg", &[], "2025-01-01T10:00:00"),
        ("/2025/02/five.jpg", &[], "2025-02-01T10:00:00"),
    ]));

    let y2026 = "source:libfolder:/2026";
    let m01 = "source:libfolder:/2026/01";
    let raw = "source:libfolder:/2026/01/RAW";
    let exports = "source:libfolder:/2026/02/Exports";
    let y2025_child = "source:libfolder:/2025/01";

    assert!(has(&h, y2026), "2026 folder is visible");
    assert!(!has(&h, raw) && !has(&h, exports) && !has(&h, y2025_child), "nested subfolders start collapsed");

    // Click 2026 (selects it and focuses the Folders tree), then press Ctrl/Cmd+Right.
    click(&mut h, y2026, false);
    press_key(&mut h, "Right", &["cmd"]);
    assert!(has(&h, m01) && has(&h, raw) && has(&h, exports), "Cmd/Ctrl+Right expands all nested subfolders of 2026");
    assert!(!has(&h, y2025_child), "sibling branch 2025 stays untouched");

    // Ctrl/Cmd+Left collapses 2026 and all of its nested subfolders.
    press_key(&mut h, "Left", &["cmd"]);
    assert!(!has(&h, m01) && !has(&h, raw) && !has(&h, exports), "Cmd/Ctrl+Left collapses 2026 and all nested subfolders");

    // Unmodified Right Arrow expands only the immediate level (months), not the nested RAW/Exports folders.
    press_key(&mut h, "Right", &[]);
    assert!(has(&h, m01), "plain Right Arrow expands one level");
    assert!(!has(&h, raw) && !has(&h, exports), "plain Right Arrow keeps deeper subfolders collapsed");

    // Automation commands work directly without the keyboard too.
    let r = h.request("engine.execute", json!({"command": "folder.expandAll", "params": {"path": "/2026"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    frames(&mut h);
    assert!(has(&h, raw) && has(&h, exports), "folder.expandAll expands via automation");

    let r = h.request("engine.execute", json!({"command": "folder.collapseAll", "params": {"path": "/2026"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    frames(&mut h);
    assert!(!has(&h, m01) && !has(&h, raw), "folder.collapseAll collapses via automation");
    press_key(&mut h, "Right", &[]);
    assert!(has(&h, m01) && !has(&h, raw) && !has(&h, exports), "reopening 2026 one level confirms nested subfolders stayed collapsed");

    // Local folder tree: Ctrl/Cmd+Right expands nested subfolders on disk and Ctrl/Cmd+Left collapses them.
    let root = std::env::temp_dir().join(format!("lc-keys-local-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("shoot").join("RAW")).unwrap();
    let root_s = root.to_string_lossy().to_string();
    let shoot_s = root.join("shoot").to_string_lossy().to_string();
    let raw_s = root.join("shoot").join("RAW").to_string_lossy().to_string();
    h.app.run("local.addRoot", json!({"path": root_s})).unwrap();
    frames(&mut h);

    let root_row = format!("source:local:{root_s}");
    let shoot_row = format!("source:local:{shoot_s}");
    let raw_row = format!("source:local:{raw_s}");
    assert!(has(&h, &root_row), "Local root listed");
    click(&mut h, &root_row, false);
    assert!(h.settle(T), "the focused Local root has its first listing before the shortcut");
    press_key(&mut h, "Right", &["cmd"]);
    assert!(h.step_until(T, |h| has(h, &raw_row)), "Cmd/Ctrl+Right expands nested Local subfolders");
    assert!(has(&h, &shoot_row));

    press_key(&mut h, "Left", &["cmd"]);
    assert!(!has(&h, &shoot_row) && !has(&h, &raw_row), "Cmd/Ctrl+Left collapses Local folder and subfolders");
    press_key(&mut h, "Right", &[]);
    assert!(h.step_until(T, |h| has(h, &shoot_row)), "reopening Local root reveals immediate child");
    h.settle(T);
    frames(&mut h);
    assert!(!has(&h, &raw_row), "nested Local subfolder stayed collapsed after Cmd/Ctrl+Left");

    let _ = std::fs::remove_dir_all(&root);
}

/// Both new folder-branch commands appear in Help ▸ Keyboard Shortcuts, and Expand All Subfolders
/// rebound by key recording fires on the new chord and no longer on its default (#3629).
#[test]
fn folder_branch_hotkeys_appear_in_keyboard_shortcuts_and_rebind() {
    let mut h = start(library(&[
        ("/lc-keymap/a/b/c/one.jpg", &[], "2026-01-05T10:00:00"),
        ("/lc-keymap/a/d/two.jpg", &[], "2026-01-06T10:00:00"),
        ("/lc-keymap/e/three.jpg", &[], "2026-01-07T10:00:00"),
    ]));
    let r = h.request("engine.execute", json!({"command": "app.shortcuts"}), T);
    assert_eq!(r["ok"], true, "{r}");
    frames(&mut h);

    // Filter the shortcuts list so both rows are in view and searchable.
    click(&mut h, "field:shortcutsSearch", false);
    let r = h.request("ui.text", json!({"text": "Subfolders"}), T);
    assert_eq!(r["ok"], true, "{r}");
    frames(&mut h);

    assert!(has(&h, "button:shortcut-folder.expandAll"), "Expand All Subfolders listed in Keyboard Shortcuts");
    assert!(has(&h, "button:shortcut-folder.collapseAll"), "Collapse All Subfolders listed in Keyboard Shortcuts");
    let text = h.painted_text();
    assert!(text.iter().any(|t| t.contains("Expand All Subfolders")), "Expand All Subfolders label shown: {text:?}");
    assert!(text.iter().any(|t| t.contains("Collapse All Subfolders")), "Collapse All Subfolders label shown: {text:?}");

    // Rebinding works by recording a modified arrow key directly in the dialog.
    click(&mut h, "button:shortcut-folder.expandAll", false);
    press_key(&mut h, "Right", &["shift"]);
    assert_eq!(
        lightcraft_ui_egui::shortcuts::shortcut_of(&h.app.ui.settings.keymap, "folder.expandAll"),
        Some("Shift+Right"),
        "recording Shift+Right updates folder.expandAll"
    );

    // Close the shortcuts dialog and verify the rebound shortcut expands all subfolders while the old one does not.
    h.app.ui.dialog = None;
    frames(&mut h);
    let top = "source:libfolder:/lc-keymap";
    let deepest = "source:libfolder:/lc-keymap/a/b/c";
    click(&mut h, top, false);
    assert!(!has(&h, deepest), "deepest subfolder starts collapsed");
    press_key(&mut h, "Right", &["cmd"]);
    assert!(!has(&h, deepest), "old default shortcut no longer fires after rebinding");
    press_key(&mut h, "Right", &["shift"]);
    assert!(has(&h, deepest), "rebound Shift+Right expands all subfolders");
    let r = h.request("engine.execute", json!({"command": "app.setShortcut", "params": {"id": "folder.collapseAll", "shortcut": "Shift+Left"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    press_key(&mut h, "Left", &["shift"]);
    press_key(&mut h, "Right", &[]);
    assert!(has(&h, "source:libfolder:/lc-keymap/a"), "plain Right still expands one level");
    assert!(!has(&h, deepest), "rebound Shift+Left collapsed the descendants too");

    h.app.run("app.setShortcut", json!({"id": "folder.expandAll", "shortcut": "Alt+1"})).unwrap();
    press_key(&mut h, "1", &["alt"]);
    assert!(has(&h, deepest), "the Alt-digit capture still routes the rebound command to the sidebar");
}

/// When keyboard focus moves in the Library sidebar without changing the selected folder,
/// Ctrl/Cmd+Right and Ctrl/Cmd+Left operate on the focused item rather than the selected item (#3629).
#[test]
fn cmd_arrows_operate_on_focused_item_not_selected_item() {
    let mut h = start(library(&[
        ("/2025/01/RAW/one.jpg", &[], "2025-01-05T10:00:00"),
        ("/2025/02/two.jpg", &[], "2025-02-05T10:00:00"),
        ("/2026/01/RAW/three.jpg", &[], "2026-01-05T10:00:00"),
        ("/2026/02/Exports/four.jpg", &[], "2026-02-05T10:00:00"),
    ]));

    let y2025 = "source:libfolder:/2025";
    let y2025_child = "source:libfolder:/2025/01";
    let y2026 = "source:libfolder:/2026";
    let y2026_raw = "source:libfolder:/2026/01/RAW";
    let y2026_exports = "source:libfolder:/2026/02/Exports";

    assert!(has(&h, y2025) && has(&h, y2026), "both year folders visible");
    assert!(!has(&h, y2025_child) && !has(&h, y2026_raw), "both start collapsed");

    // Click 2025 so it is selected, then move keyboard focus down to 2026 without selecting it.
    click(&mut h, y2025, false);
    assert_eq!(h.app.session.library_folder.as_deref(), Some("/2025"), "2025 is selected");
    let command = egui::Modifiers::COMMAND | if h.view.ctx.os().is_mac() { egui::Modifiers::MAC_CMD } else { egui::Modifiers::CTRL };
    for pressed in [true, false] {
        for (key, modifiers) in [(egui::Key::ArrowDown, egui::Modifiers::NONE), (egui::Key::ArrowRight, command)] {
            h.app.synthetic.push(egui::Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers });
        }
    }
    frames(&mut h);
    assert_eq!(h.app.session.library_folder.as_deref(), Some("/2025"), "Down moved focus only; 2025 remains selected");

    assert!(has(&h, y2026_raw) && has(&h, y2026_exports), "Cmd/Ctrl+Right expands the focused folder (2026) and all subfolders");
    assert!(!has(&h, y2025_child), "the selected folder (2025) stays untouched");

    press_key(&mut h, "Left", &["cmd"]);
    assert!(!has(&h, y2026_raw) && !has(&h, y2026_exports), "Cmd/Ctrl+Left collapses the focused folder (2026) and all subfolders");
    assert!(!has(&h, y2025_child), "the selected folder (2025) stays untouched");

    // A named collapse removes the focused child without moving focus outside the sidebar.
    press_key(&mut h, "Right", &["cmd"]);
    press_key(&mut h, "Down", &[]);
    h.app.run("folder.collapseAll", json!({"path": "/2026", "kind": "libraryFolder"})).unwrap();
    assert!(h.app.run("folder.expandAll", json!({})).unwrap_err().contains("no subfolders"));
    frames(&mut h);
    assert!(!has(&h, y2025_child), "queued commands must not fall back to the selected folder");

    // Local tree: select root A, move keyboard focus down to root B, and verify Ctrl/Cmd+Right/Left act on B.
    let base = std::env::temp_dir().join(format!("lc-focus-local-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let root_a = base.join("a-selected");
    let root_b = base.join("b-focused");
    std::fs::create_dir_all(root_a.join("nested").join("deep")).unwrap();
    std::fs::create_dir_all(root_b.join("shoot").join("RAW")).unwrap();
    let a_s = root_a.to_string_lossy().to_string();
    let b_s = root_b.to_string_lossy().to_string();
    let a_child = format!("source:local:{}", root_a.join("nested").to_string_lossy());
    let b_raw = format!("source:local:{}", root_b.join("shoot").join("RAW").to_string_lossy());
    h.app.run("local.addRoot", json!({"path": a_s})).unwrap();
    h.app.run("local.addRoot", json!({"path": b_s})).unwrap();
    frames(&mut h);

    click(&mut h, &format!("source:local:{a_s}"), false);
    press_key(&mut h, "Down", &[]);
    assert!(h.settle(T), "the newly focused Local row has its first listing");
    press_key(&mut h, "Right", &["cmd"]);
    assert!(h.step_until(T, |h| has(h, &b_raw)), "Cmd/Ctrl+Right expands focused Local root B");
    assert!(!has(&h, &a_child), "selected Local root A stays collapsed");

    press_key(&mut h, "Left", &["cmd"]);
    assert!(!has(&h, &b_raw), "Cmd/Ctrl+Left collapses focused Local root B");

    let _ = std::fs::remove_dir_all(&base);
}

/// A chord followed by an arrow in the same input batch acts on the row that had focus when it was pressed,
/// not on the row the later arrow moves to (#3629).
#[test]
fn cmd_arrow_acts_on_the_row_focused_before_a_later_arrow_in_the_batch() {
    let mut h = start(library(&[
        ("/2025/01/RAW/one.jpg", &[], "2025-01-05T10:00:00"),
        ("/2025/02/two.jpg", &[], "2025-02-05T10:00:00"),
        ("/2026/01/RAW/three.jpg", &[], "2026-01-05T10:00:00"),
        ("/2026/02/Exports/four.jpg", &[], "2026-02-05T10:00:00"),
    ]));
    let (y2025_child, y2026_raw) = ("source:libfolder:/2025/01", "source:libfolder:/2026/01/RAW");
    assert!(!has(&h, y2025_child) && !has(&h, y2026_raw), "both start collapsed");
    click(&mut h, "source:libfolder:/2025", false);
    let command = egui::Modifiers::COMMAND | if h.view.ctx.os().is_mac() { egui::Modifiers::MAC_CMD } else { egui::Modifiers::CTRL };
    for pressed in [true, false] {
        for (key, modifiers) in [(egui::Key::ArrowRight, command), (egui::Key::ArrowDown, egui::Modifiers::NONE)] {
            h.app.synthetic.push(egui::Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers });
        }
    }
    frames(&mut h);
    assert!(has(&h, y2025_child), "Cmd/Ctrl+Right expands the row that had focus when it was pressed (2025)");
    assert!(!has(&h, y2026_raw), "the row the later Down moved to (2026) stays collapsed");
}

/// When a folder appears under overlapping Local places (e.g. Pictures at top level and inside
/// Home), `folder.expandAll` / `folder.collapseAll` accepts an explicit `place` to address a
/// specific occurrence, defaults to the most specific containing place, and returns the chosen
/// `place` in the result (#3629).
#[test]
fn local_automation_selects_and_returns_overlapping_place() {
    let base = std::env::temp_dir().join(format!("lc-overlap-local-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let pics = base.join("Pictures");
    let raw = pics.join("2026").join("RAW");
    std::fs::create_dir_all(&raw).unwrap();
    let base_s = base.to_string_lossy().to_string();
    let pics_s = pics.to_string_lossy().to_string();
    let raw_s = raw.to_string_lossy().to_string();

    let mut h = start(Session::new());
    h.app.run("local.addRoot", json!({"path": base_s})).unwrap();
    h.app.run("local.addRoot", json!({"path": pics_s})).unwrap();
    frames(&mut h);

    // Default (no `place`): targets the most specific containing place (`Pictures` at top level).
    let r = execute(&mut h, "folder.expandAll", json!({"kind": "local", "path": pics_s}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["place"], pics_s, "defaults to most specific containing place");
    let raw_row = format!("source:local:{raw_s}");
    assert!(h.step_until(T, |h| has(h, &raw_row)), "top-level Pictures occurrence expanded");

    // Collapse the top-level occurrence, then expand only the overlapping occurrence inside `base`.
    let r = execute(&mut h, "folder.collapseAll", json!({"kind": "local", "path": pics_s}));
    assert_eq!(r["ok"], true, "{r}");
    frames(&mut h);
    assert!(!has(&h, &raw_row), "top-level Pictures occurrence collapsed");

    // Target the nested occurrence with its ancestor closed. Opening that ancestor later applies the saved instruction.
    let r = execute(&mut h, "folder.expandAll", json!({"kind": "local", "path": pics_s, "place": base_s}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["place"], base_s, "explicit place addresses the Home/base occurrence");
    assert_eq!(r["result"]["deferred"], true, "the nested occurrence is under a closed ancestor");
    frames(&mut h);
    assert!(!has(&h, &raw_row), "the request does not automatically open the ancestor");
    click(&mut h, &toggle("folder", &base_s), false);
    assert!(h.step_until(T, |h| has(h, &raw_row)), "overlapping Pictures occurrence inside base expanded");
    click(&mut h, &toggle("folder", &base_s), false);
    assert!(h.step_until(T, |h| !has(h, &raw_row)), "closing Home/base hides the inner Pictures expansion");

    let _ = std::fs::remove_dir_all(&base);
}

/// `folder.expandAll` / `folder.collapseAll` refuse targets no sidebar row reads and malformed
/// parameters, find a Local row however its path is spelled, and leave alone a row that was
/// focused in a Library panel that is no longer shown (#3629).
#[test]
fn folder_branch_automation_refuses_what_it_cannot_do() {
    let base = std::env::temp_dir().join(format!("lc-refuse-local-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("shoot").join("RAW")).unwrap();
    std::fs::create_dir_all(base.join("fresh").join("deep")).unwrap();
    std::fs::create_dir_all(base.join(".private")).unwrap();
    let deepest = base.join("a/b/c/d/e/f/g/h");
    std::fs::create_dir_all(deepest.join("child")).unwrap();
    std::fs::write(base.join("notes.txt"), "").unwrap();
    let base_s = base.to_string_lossy().to_string();
    let outside = base.with_extension("outside").to_string_lossy().to_string();

    // two folders in each year, so both years start closed and Down from 2025 lands on 2026;
    // omit built-in Local places so a temp dir inside Home (e.g. on Windows) cannot match Home
    let session = library(&[
        ("/2025/01/one.jpg", &[], "2025-01-05T10:00:00"),
        ("/2025/02/two.jpg", &[], "2025-02-05T10:00:00"),
        ("/2026/01/three.jpg", &[], "2026-01-05T10:00:00"),
        ("/2026/02/four.jpg", &[], "2026-02-05T10:00:00"),
    ]);
    let mut h = Headless::new(
        LightcraftApp::new(session, Services { png: None, local_places: Some(Vec::new()), ..Default::default() }),
        [1400.0, 1400.0],
        1.0,
    );
    let r = h.request("ui.set", json!({"view": "photoGrid", "leftPanel": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    settle(&mut h);
    h.app.run("local.addRoot", json!({"path": base_s})).unwrap();
    frames(&mut h);

    for params in [
        json!({"kind": "local", "path": outside}),
        json!({"kind": "local", "path": base.join("does-not-exist").to_string_lossy()}),
        json!({"kind": "local", "path": base.join("notes.txt").to_string_lossy()}),
        json!({"kind": "local", "path": base.join(".private").to_string_lossy()}),
        json!({"kind": "local", "path": base.join("shoot").to_string_lossy(), "place": base.parent().unwrap().join("..").to_string_lossy()}),
        json!({"kind": "libraryFolder", "path": "/nowhere"}),
        json!({"path": "/nowhere"}),
        json!({"path": 5}),
        json!({"kind": 7, "path": "/2026"}),
        json!({"path": base_s, "place": {}}),
        json!({"kind": "local"}),
    ] {
        let r = execute(&mut h, "folder.expandAll", params.clone());
        assert_eq!(r["ok"], false, "{params}: {r}");
    }

    for params in [json!({"kind": "local", "path": deepest}), json!({"path": deepest})] {
        let r = execute(&mut h, "folder.expandAll", params);
        assert_eq!(r["ok"], false, "{r}");
        assert!(r["error"].as_str().unwrap_or_default().contains("deepest level Local shows"), "{r}");
    }

    h.app.run("library.browse", json!({"path": deepest})).unwrap();
    frames(&mut h);
    h.view.ctx.memory_mut(|memory| memory.request_focus(egui::Id::unique("outside-library")));
    let r = execute(&mut h, "folder.expandAll", json!({}));
    assert_eq!(r["ok"], false, "{r}");
    assert!(r["error"].as_str().unwrap_or_default().contains("deepest level Local shows"), "the selected folder reports the depth limit: {r}");
    h.app.run("library.source", json!({"kind": "all"})).unwrap();

    let spelled = format!("{}/", base.join("shoot").join(".").to_string_lossy());
    let r = execute(&mut h, "folder.expandAll", json!({"kind": "local", "path": spelled}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["path"], base.join("shoot").to_string_lossy().to_string(), "the path the row is keyed by");

    // Explicit Local path without `kind`: an uncached folder reports pending rather than unknown, then resolves to `local`.
    let uncached = base.join("fresh").join("deep");
    let uncached_s = uncached.to_string_lossy().to_string();
    let first = h.request("engine.execute", json!({"command": "folder.expandAll", "params": {"path": uncached_s}}), T);
    if first["ok"] == false {
        assert!(
            first["error"].as_str().unwrap_or("").contains("still being listed in Local"),
            "uncached no-kind Local path must report pending listing: {first}"
        );
    }
    let ok = execute(&mut h, "folder.expandAll", json!({"path": uncached_s}));
    assert_eq!(ok["ok"], true, "{ok}");
    assert_eq!(ok["result"]["kind"], "local", "{ok}");
    assert_eq!(ok["result"]["path"], uncached_s, "{ok}");

    // Focus 2026 with 2025 selected, then close the Library panel: the selected folder is the target again.
    click(&mut h, "source:libfolder:/2025", false);
    press_key(&mut h, "Down", &[]);
    frames(&mut h);
    let r = h.request("engine.execute", json!({"command": "folder.expandAll"}), T);
    assert_eq!(r["result"]["path"], "/2026", "{r}");
    let r = h.request("ui.set", json!({"leftPanel": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    frames(&mut h);
    let r = h.request("engine.execute", json!({"command": "folder.expandAll"}), T);
    assert_eq!(r["result"]["path"], "/2025", "{r}");

    for cmd in ["folder.expandAll", "folder.collapseAll"] {
        for bad in [json!([]), json!("bad"), json!(42), json!(true)] {
            let r = h.request("engine.execute", json!({"command": cmd, "params": bad}), T);
            assert_eq!(r["ok"], false, "{cmd} must reject non-object params {bad}: {r}");
        }
    }

    let r = h.request("ui.set", json!({"leftPanel": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    frames(&mut h);

    // Focusing a Local root while another is selected, then hiding the focused root between frames,
    // invalidates stale focus and falls back to the selected root; hiding the selected one too fails.
    let stale_base = std::env::temp_dir().join(format!("lc-stale-focus-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&stale_base);
    let keep_root = stale_base.join("a-keep");
    let stale_root = stale_base.join("b-stale");
    let stale2_root = stale_base.join("c-stale");
    std::fs::create_dir_all(keep_root.join("nested")).unwrap();
    std::fs::create_dir_all(stale_root.join("child")).unwrap();
    std::fs::create_dir_all(stale2_root.join("child")).unwrap();
    let keep_s = keep_root.to_string_lossy().to_string();
    let stale_s = stale_root.to_string_lossy().to_string();
    let stale2_s = stale2_root.to_string_lossy().to_string();
    h.app.run("local.addRoot", json!({"path": keep_s})).unwrap();
    h.app.run("local.addRoot", json!({"path": stale_s})).unwrap();
    frames(&mut h);
    click(&mut h, &format!("source:local:{keep_s}"), false);
    press_key(&mut h, "Down", &[]);
    // `run` below doesn't try again while `a-keep` is still being listed on its worker, as `execute` does. `a-keep` is
    // closed, so `settle` doesn't wait for its listing (only the focus prefetch reads it): collapsing it, which needs
    // the listing, is tried again until that listing has landed and is kept for the `run` below.
    assert!(h.settle(T), "Local listings settle before a-keep is listed");
    let r = execute(&mut h, "folder.collapseAll", json!({"path": keep_s}));
    assert_eq!(r["ok"], true, "a-keep is listed: {r}");
    h.app.run("local.hide", json!({"path": stale_s})).unwrap();
    let ok = h.app.run("folder.expandAll", json!({})).expect("stale focus clears and falls back to selected root");
    assert_eq!(ok["path"], keep_s, "{ok}");

    h.app.run("local.addRoot", json!({"path": stale2_s})).unwrap();
    // Wait for `a-keep`'s background subfolder listing from `folder.expandAll` above to settle so
    // `c-stale` below it does not shift mid-click on slower filesystems (e.g. Windows CI).
    assert!(h.settle(T), "Local listings settle before clicking c-stale");
    click(&mut h, &format!("source:local:{stale2_s}"), false);
    h.app.run("local.hide", json!({"path": stale2_s})).unwrap();
    assert!(h.app.run("folder.expandAll", json!({})).is_err(), "hiding the focused+selected Local root fails expandAll");
    let _ = std::fs::remove_dir_all(&stale_base);

    // Focusing a non-branch row (All Photos) continues to refuse branch expansion.
    click(&mut h, "source:all", false);
    let r = h.request("engine.execute", json!({"command": "folder.expandAll"}), T);
    assert_eq!(r["ok"], false, "focusing All Photos (leaf) must refuse expandAll: {r}");

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn browsed_folder_under_hidden_ancestor_expands_under_transient_place() {
    let base = std::env::temp_dir().join(format!("lc-hidden-ancestor-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let home = base.join("home");
    let photos = home.join(".dot").join("Photos");
    let raw = photos.join("Trip").join("RAW");
    let child = raw.join("Selects");
    let shoot = home.join(".dot2").join("Shoot");
    let shoot_child = shoot.join("Selects");
    std::fs::create_dir_all(&child).unwrap();
    std::fs::create_dir_all(&shoot_child).unwrap();
    let home_s = home.to_string_lossy().to_string();
    let photos_s = photos.to_string_lossy().to_string();
    let raw_s = raw.to_string_lossy().to_string();
    let child_s = child.to_string_lossy().to_string();
    let shoot_s = shoot.to_string_lossy().to_string();
    let shoot_child_s = shoot_child.to_string_lossy().to_string();

    let mut h = start(library(&[]));
    h.app.run("local.addRoot", json!({"path": home_s})).unwrap();
    frames(&mut h);

    // Part A: Local section collapsed, transient browse_root established on Photos then navigated to Photos/Trip/RAW.
    click(&mut h, "sidebarSectionChevron:local", false);
    assert!(!has(&h, &format!("source:local:{home_s}")), "Local section starts collapsed");
    let r = h.request("engine.execute", json!({"command": "library.browse", "params": {"path": photos_s}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(T, |h| h.app.ui.local_browse_root.as_deref() == Some(photos_s.as_str())));

    let r = h.request("engine.execute", json!({"command": "library.browse", "params": {"path": raw_s}}), T);
    assert_eq!(r["ok"], true, "{r}");

    let r = execute(&mut h, "folder.expandAll", json!({}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["kind"], "local", "{r}");
    assert_eq!(r["result"]["place"], photos_s, "transient place below hidden ancestor is selected: {r}");
    assert_eq!(r["result"]["path"], raw_s, "{r}");

    click(&mut h, "sidebarSectionChevron:local", false);
    assert!(
        h.step_until(T, |h| has(h, &format!("source:local:{raw_s}")) && has(h, &format!("source:local:{child_s}"))),
        "expanding Local shows both the browsed folder and its expanded child under the transient place"
    );

    // Part B: leftPanel hidden so local_now has not run for the new path yet; dot_ancestors resolves the transient place.
    let r = h.request("ui.set", json!({"leftPanel": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    frames(&mut h);
    let r = h.request("engine.execute", json!({"command": "library.browse", "params": {"path": shoot_s}}), T);
    assert_eq!(r["ok"], true, "{r}");

    let r = execute(&mut h, "folder.expandAll", json!({}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["kind"], "local", "{r}");
    assert_eq!(r["result"]["place"], shoot_s, "dot_ancestors picks transient place before local_now runs: {r}");
    assert_eq!(r["result"]["path"], shoot_s, "{r}");

    let r = h.request("ui.set", json!({"leftPanel": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(
        h.step_until(T, |h| has(h, &format!("source:local:{shoot_child_s}"))),
        "reopening Library shows Shoot expanded under its transient place"
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn focused_leaf_keyword_refuses_instead_of_acting_on_selected_folder() {
    let session = library(&[("/2025/01/RAW/one.jpg", &["Alpha|Beta", "Zebra"], "2025-01-05T10:00:00")]);
    let mut h = Headless::new(
        LightcraftApp::new(session, Services { png: None, local_places: Some(Vec::new()), ..Default::default() }),
        [1400.0, 1400.0],
        1.0,
    );
    let r = h.request(
        "ui.set",
        json!({
            "view": "photoGrid",
            "leftPanel": true,
            "sidebar": [{"id": "albums", "hidden": true}, "folders", {"id": "local", "hidden": true}, {"id": "byDate", "hidden": true}, "keywords"]
        }),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    settle(&mut h);

    click(&mut h, "source:libfolder:/2025", false);
    assert_eq!(h.app.session.source, lightcraft_engine::LibrarySource::LibraryFolder);
    assert_eq!(h.app.session.library_folder.as_deref(), Some("/2025"));
    press_key(&mut h, "Right", &["cmd"]);
    assert!(has(&h, "source:libfolder:/2025/01/RAW"), "/2025 expands recursively before moving focus");

    // Tab until the Keywords list takes focus (checking Cmd/Ctrl+Right both before and after `Down`
    // in case entering the list places lead on row 0 immediately or requires a first `Down`).
    for _ in 0..20 {
        press_key(&mut h, "Tab", &[]);
        press_key(&mut h, "Right", &["cmd"]);
        if has(&h, "source:keyword:Alpha|Beta") {
            break;
        }
        press_key(&mut h, "Down", &[]);
        press_key(&mut h, "Right", &["cmd"]);
        if has(&h, "source:keyword:Alpha|Beta") {
            break;
        }
    }
    assert!(has(&h, "source:keyword:Alpha|Beta"), "Tab loop should reach Keywords list and expand Alpha");
    assert_eq!(h.app.session.source, lightcraft_engine::LibrarySource::LibraryFolder);
    assert_eq!(h.app.session.library_folder.as_deref(), Some("/2025"), "Tab/Down must not change selected folder");

    // Collapse `Alpha` (confirming Keywords has focus), then move focus down to top-level leaf `Zebra`.
    press_key(&mut h, "Left", &["cmd"]);
    assert!(!has(&h, "source:keyword:Alpha|Beta"), "Cmd/Ctrl+Left collapses focused Alpha keyword");
    assert!(has(&h, "source:libfolder:/2025/01/RAW"), "selected folder /2025 stays expanded");
    press_key(&mut h, "Down", &[]);
    frames(&mut h);

    let r = h.request("engine.execute", json!({"command": "folder.collapseAll"}), T);
    assert_eq!(r["ok"], false, "focused leaf keyword must refuse instead of collapsing selected folder: {r}");
    assert!(has(&h, "source:libfolder:/2025/01/RAW"), "selected folder /2025 must remain expanded");

    press_key(&mut h, "Left", &["cmd"]);
    assert!(has(&h, "source:libfolder:/2025/01/RAW"), "Cmd/Ctrl+Left on focused leaf keyword must not collapse /2025");

    h.app.ui.sidebar.set_hidden(lightcraft_ui_egui::sidebar::SidebarSection::Keywords, true);
    let result = h.app.run("folder.collapseAll", json!({})).unwrap();
    assert_eq!(result["path"], "/2025", "a hidden keyword leaf no longer owns the shortcut");
}

#[test]
fn stale_folder_focus_is_discarded_when_the_keyboard_owner_changes() {
    let mut h = start(library(&[("/2025/01/one.jpg", &[], "2025-01-05T10:00:00")]));
    click(&mut h, "source:libfolder:/2025", false);
    press_key(&mut h, "Right", &["cmd"]);
    press_key(&mut h, "Down", &[]);
    h.view.ctx.memory_mut(|m| m.request_focus(egui::Id::unique("another-control")));
    let result = h.app.run("folder.collapseAll", json!({})).unwrap();
    assert_eq!(result["path"], "/2025", "focus outside the sidebar uses the selected folder");
}

/// Focus that is in the sidebar but on no row (a section header, or a list just entered by Tab)
/// is not "outside the sidebar": the branch commands refuse there instead of acting on the
/// selected folder, which may be in another section and off screen.
#[test]
fn branch_commands_do_not_fall_back_to_selected_folder_while_sidebar_has_focus() {
    let session = library(&[("/2025/01/RAW/one.jpg", &["Alpha|Beta"], "2025-01-05T10:00:00")]);
    let mut h = Headless::new(
        LightcraftApp::new(session, Services { png: None, local_places: Some(Vec::new()), ..Default::default() }),
        [1400.0, 1400.0],
        1.0,
    );
    let r = h.request(
        "ui.set",
        json!({
            "view": "photoGrid",
            "leftPanel": true,
            "sidebar": ["albums", "folders", {"id": "local", "hidden": true}, "byDate", "keywords"]
        }),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    settle(&mut h);

    click(&mut h, "source:libfolder:/2025", false);
    let r = h.request("engine.execute", json!({"command": "folder.expandAll"}), T);
    assert_eq!(r["ok"], true, "{r}");
    frames(&mut h);

    let stops = ["sidebarSection:byDate", "source:date:2025", "sidebarSection:keywords", "source:keyword:Alpha"];
    let mut checked = std::collections::HashSet::new();
    for _ in 0..20 {
        press_key(&mut h, "Tab", &[]);
        // Egui can focus the whole docking arena on behalf of one of its members. Read the
        // SDK's actual collection stop so that the arena's rect can't match every row.
        let ctx = &h.view.ctx;
        let Some(focus) = craft::ui::runtime::focus::focused_rec(ctx)
            .filter(|rec| rec.stop.part.is_none() && rec.stop.role.moves)
            .and_then(|rec| ctx.read_response(rec.stop.id))
            .filter(|response| response.has_focus())
        else {
            continue;
        };
        for stop in stops {
            // Section headers and lists each own one focusable collection. Match its actual
            // rectangle to the registered header or a row inside that collection.
            let owns_stop = h.app.widgets.iter().any(|(id, rect)| {
                // Sample the label side: the Keywords header also has a separate add button.
                let label_side = egui::pos2(rect.left() + rect.width() * 0.25, rect.center().y);
                id == stop && focus.rect.contains(label_side)
            });
            if !owns_stop || !checked.insert(stop) {
                continue;
            }
            let r = h.request("engine.execute", json!({"command": "folder.collapseAll"}), T);
            assert_eq!(r["ok"], false, "{stop} must refuse instead of using the selected folder: {r}");
            assert!(has(&h, "source:libfolder:/2025/01/RAW"), "{stop} must leave /2025 expanded");
        }
        if checked.len() == stops.len() {
            break;
        }
    }
    assert_eq!(checked, stops.into_iter().collect(), "Tab should reach every named stop");

    // The title keeps focus on a mouse press and is not a stop in this Tab sequence.
    // Give keyboard focus to its actual list response to exercise finding #21.
    let title = h.app.widget_hits.iter().find(|(id, _)| id == "sidebarTitle").unwrap().1.id;
    h.view.ctx.memory_mut(|memory| memory.request_focus(title));
    frames(&mut h);
    press_key(&mut h, "Down", &[]);
    assert!(h.view.ctx.read_response(title).is_some_and(|response| response.has_focus()));
    press_key(&mut h, "Left", &["cmd"]);
    assert!(has(&h, "source:libfolder:/2025/01/RAW"), "the title shortcut must leave /2025 expanded");
    let error = h.app.run("folder.collapseAll", json!({})).unwrap_err();
    assert!(error.contains("no subfolders"), "{error}");

    // A header's + is in the sidebar too, whether it opens a menu (Albums) or a dialog (Keywords).
    use craft::ui::runtime::focus;
    for button in ["icon:albumNew", "icon:keywordNew"] {
        let id = h.app.widget_hits.iter().find(|(id, _)| id == button).unwrap().1.id;
        focus::request(&h.view.ctx, focus::FocusTarget::Id(id));
        frames(&mut h);
        assert!(focus::is_focused(&h.view.ctx, id), "{button} holds focus");
        let r = h.request("engine.execute", json!({"command": "folder.collapseAll"}), T);
        let error = r["error"].as_str().unwrap_or_default();
        assert!(error.contains("no subfolders"), "{button} must refuse instead of using the selected folder: {r}");
        frames(&mut h);
        assert!(has(&h, "source:libfolder:/2025/01/RAW"), "{button} must leave /2025 expanded");
    }
}

#[test]
fn by_date_keeps_its_focused_branch_when_scrolled_out_of_view() {
    let photos: Vec<_> = (1926..=2025).map(|year| (format!("/folder-{year}/one.jpg"), format!("{year}-01-05T10:00:00"))).collect();
    let refs: Vec<_> = photos.iter().map(|(path, date)| (path.as_str(), &[][..], date.as_str())).collect();
    let mut h = start(library(&refs));
    let r = h.request(
        "ui.set",
        json!({"sidebar": [{"id": "albums", "hidden": true}, "byDate", "folders", {"id": "local", "hidden": true}, {"id": "keywords", "hidden": true}]}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    frames(&mut h);
    click(&mut h, "source:date:2025", false);
    let result = h.app.run("folder.expandAll", json!({})).unwrap();
    assert_eq!(result["kind"], "date");
    assert_eq!(result["path"], "2025");
    frames(&mut h);

    let r = h.request("ui.scroll", json!({"dy": -10000.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    frames(&mut h);
    let last = h.app.widgets.iter().find(|(id, _)| id == "source:date:1926").expect("By Date is still present in the sidebar").1;
    assert!(last.bottom() < 0.0, "even the last date row scrolled above the window: {last:?}");
    let retained = h.app.widgets.iter().find(|(id, _)| id == "source:date:2025").expect("the held focus row stays addressable").1;
    assert!(retained.bottom() < 0.0, "the retained row has an offscreen automation rectangle: {retained:?}");
    let result = h.app.run("folder.collapseAll", json!({})).unwrap();
    assert_eq!(result["kind"], "date");
    assert_eq!(result["path"], "2025", "the out-of-view list still owns focus");
}

#[test]
fn folders_keep_the_focused_branch_when_scrolled_out_of_view() {
    let photos: Vec<_> = (1926..=2025).map(|year| (format!("/folder-{year}/sub/one.jpg"), format!("{year}-01-05T10:00:00"))).collect();
    let refs: Vec<_> = photos.iter().map(|(path, date)| (path.as_str(), &[][..], date.as_str())).collect();
    let mut h = start(library(&refs));
    let r = h.request(
        "ui.set",
        json!({"sidebar": [{"id": "albums", "hidden": true}, "folders", "byDate", {"id": "local", "hidden": true}, {"id": "keywords", "hidden": true}]}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    frames(&mut h);
    click(&mut h, "source:libfolder:/folder-1926", false);
    h.app.run("folder.collapseAll", json!({"path": "/folder-1926", "kind": "libraryFolder"})).unwrap();
    frames(&mut h);
    press_key(&mut h, "Down", &[]);
    assert_eq!(h.app.run("folder.expandAll", json!({})).unwrap()["path"], "/folder-1927");
    frames(&mut h);
    let r = h.request("ui.scroll", json!({"dy": -10000.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    frames(&mut h);
    let last = h.app.widgets.iter().find(|(id, _)| id == "source:libfolder:/folder-2025").expect("Folders remains in the sidebar").1;
    assert!(last.bottom() < 0.0, "the Folders list is above the window: {last:?}");
    assert_eq!(h.app.run("folder.collapseAll", json!({})).unwrap()["path"], "/folder-1927", "the clipped list retains its lead");
}

#[test]
fn focused_album_folder_refuses_after_its_last_child_is_deleted() {
    let mut h = start(library(&[("/2025/01/RAW/one.jpg", &[], "2025-01-05T10:00:00")]));
    let folder = make(&mut h, json!({"name": "Trips", "folder": true}));
    let album = make(&mut h, json!({"name": "Europe", "parent": folder}));
    click(&mut h, "source:libfolder:/2025", false);
    press_key(&mut h, "Right", &["cmd"]);
    assert!(has(&h, "source:libfolder:/2025/01/RAW"));
    click(&mut h, &format!("source:folder:{folder}"), false);
    let result = h.app.run("folder.expandAll", json!({})).unwrap();
    assert_eq!(result["kind"], "albumFolder", "the album folder holds focus");

    // Delete the child without another draw so the command must revalidate the cached focus.
    h.app.session.execute("album.delete", &json!({"id": album})).unwrap();
    let error = h.app.run("folder.collapseAll", json!({})).unwrap_err();
    assert!(error.contains("no subfolders"), "{error}");
    frames(&mut h);
    assert!(has(&h, "source:libfolder:/2025/01/RAW"), "the selected Folders branch stays open");
}

#[test]
fn focused_folders_leaf_does_not_fall_back_to_selected_branch() {
    let mut h = start(library(&[("/2025/01/one.jpg", &[], "2025-01-05T10:00:00")]));
    click(&mut h, "source:libfolder:/2025", false);
    press_key(&mut h, "Right", &["cmd"]);
    press_key(&mut h, "Down", &[]);
    assert_eq!(h.app.session.library_folder.as_deref(), Some("/2025"), "Down moves focus only");
    for params in [json!({"kind": "libraryFolder", "path": "/2025/01"}), json!({"path": "/2025/01"})] {
        assert!(h.app.run("folder.expandAll", params).unwrap_err().contains("no subfolders"));
    }

    let r = h.request("engine.execute", json!({"command": "folder.collapseAll"}), T);
    assert_eq!(r["ok"], false, "the focused childless /2025/01 must refuse: {r}");
    assert!(has(&h, "source:libfolder:/2025/01"), "the selected parent stays expanded");

    // Hide Folders without drawing another frame: the recorded leaf must be revalidated.
    h.app.ui.sidebar.set_hidden(lightcraft_ui_egui::sidebar::SidebarSection::Folders, true);
    let r = h.app.run("folder.collapseAll", json!({})).unwrap();
    assert_eq!(r["path"], "/2025", "the hidden leaf no longer blocks the selected-folder fallback");
}

#[test]
fn library_collapse_before_draw_wins_over_selection_reveal() {
    let mut h = start(library(&[
        ("/2025/01/one.jpg", &[], "2025-01-05T10:00:00"),
        ("/2025/02/two.jpg", &[], "2025-02-05T10:00:00"),
        ("/2026/01/three.jpg", &[], "2026-01-05T10:00:00"),
    ]));
    h.app.run("library.source", json!({"kind": "libraryFolder", "path": "/2025/01"})).unwrap();
    let r = h.app.run("folder.collapseAll", json!({"kind": "libraryFolder", "path": "/2025"})).unwrap();
    assert_eq!(r["open"], false);
    frames(&mut h);
    assert!(!has(&h, "source:libfolder:/2025/01"), "the selected child stays under its collapsed parent");

    h.app.run("library.source", json!({"kind": "libraryFolder", "path": "/2025/02"})).unwrap();
    frames(&mut h);
    assert!(has(&h, "source:libfolder:/2025/02"), "a later selection still reveals its ancestors");

    h.app.run("app.showInFolders", json!({"id": 1})).unwrap();
    h.app.run("folder.collapseAll", json!({"kind": "libraryFolder", "path": "/2025"})).unwrap();
    frames(&mut h);
    assert!(!has(&h, "source:libfolder:/2025/01"), "a pending Show in Folders must not undo an explicit collapse");

    h.app.run("folder.collapseAll", json!({"kind": "libraryFolder", "path": "/2026"})).unwrap();
    frames(&mut h);
    assert!(!has(&h, "source:libfolder:/2026/01"), "the other branch starts closed");
    h.app.run("app.showInFolders", json!({"id": 3})).unwrap();
    h.app.run("library.source", json!({"kind": "libraryFolder", "path": "/2025/02"})).unwrap();
    h.app.run("folder.collapseAll", json!({"kind": "libraryFolder", "path": "/2025"})).unwrap();
    frames(&mut h);
    assert!(!has(&h, "source:libfolder:/2025/02"), "an unrelated Show in Folders must not reopen the collapsed branch");
    assert!(has(&h, "source:libfolder:/2026/01"), "the pending Show in Folders still reveals its own branch");
}

#[test]
fn first_control_request_updates_the_host_sidebar_context() {
    let session = library(&[("/2025/01/RAW/one.jpg", &[], "2025-01-05T10:00:00")]);
    let mut h = Headless::new(LightcraftApp::new(session, Services { png: None, ..Default::default() }), [1400.0, 1400.0], 1.0);
    h.app.ui.left_panel = true;
    h.app.ui.view = lightcraft_ui_egui::state::ViewMode::PhotoGrid;
    let r = h.request("engine.execute", json!({"command": "folder.expandAll", "params": {"kind": "libraryFolder", "path": "/2025"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(T, |h| has(h, "source:libfolder:/2025/01/RAW")), "the first command opens the real sidebar");
}

#[test]
fn local_collapse_before_first_draw_is_not_undone_by_browse_reveal() {
    let root = std::env::temp_dir().join(format!("lc-local-reveal-{}", std::process::id()));
    let browsed = root.join("child").join("browsed");
    std::fs::create_dir_all(&browsed).unwrap();

    let mut h = start(Session::new());
    h.app.run("local.addRoot", json!({"path": root})).unwrap();
    click(&mut h, "sidebarSectionChevron:local", false);
    let r = h.request("engine.execute", json!({"command": "library.browse", "params": {"path": browsed}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = execute(&mut h, "folder.collapseAll", json!({"kind": "local", "path": root}));
    assert_eq!(r["ok"], true, "{r}");

    click(&mut h, "sidebarSectionChevron:local", false);
    assert!(h.settle(T));
    let child = format!("source:local:{}", root.join("child").display());
    assert!(!has(&h, &child), "the pending browse reveal must not reopen the collapsed place");
    click(&mut h, &toggle("folder", root.display()), false);
    assert!(h.step_until(T, |h| has(h, &child)), "the place opens one level");
    assert!(h.settle(T));
    assert!(!has(&h, &format!("source:local:{}", browsed.display())), "recursive collapse also leaves the child closed");

    h.app.run("library.source", json!({"kind": "all"})).unwrap();
    frames(&mut h);
    h.app.run("library.browse", json!({"path": browsed})).unwrap();
    assert!(h.step_until(T, |h| has(h, &format!("source:local:{}", browsed.display()))), "a later browse of the same path reveals it again");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn focused_local_leaf_refuses_instead_of_acting_on_selected_folder() {
    let root = std::env::temp_dir().join(format!("lc-local-leaf-{}", std::process::id()));
    let child = root.join("child");
    std::fs::create_dir_all(&child).unwrap();
    let mut h = start(Session::new());
    h.app.run("local.addRoot", json!({"path": root})).unwrap();
    click(&mut h, &format!("source:local:{}", root.display()), false);
    let r = execute(&mut h, "folder.expandAll", json!({"kind": "local", "path": root}));
    assert_eq!(r["ok"], true, "{r}");
    let row = format!("source:local:{}", child.display());
    assert!(h.step_until(T, |h| has(h, &row)));
    // The child is open through the recursive expansion, so until its own listing lands the
    // command cannot tell a leaf from a branch and treats it as an open one: wait for the listing.
    assert!(h.settle(T));
    press_key(&mut h, "Down", &[]);
    assert!(h.settle(T));
    let r = execute(&mut h, "folder.collapseAll", json!({}));
    assert_eq!(r["ok"], false, "{r}");
    assert!(r["error"].as_str().unwrap_or_default().contains("no subfolders"), "{r}");
    assert!(has(&h, &row), "the selected parent must stay expanded");

    h.app.run("library.browse", json!({"path": child})).unwrap();
    frames(&mut h);
    h.view.ctx.memory_mut(|m| m.request_focus(egui::Id::unique("outside-library")));
    let refused = execute(&mut h, "folder.expandAll", json!({}));
    assert_eq!(refused["error"], "The selected folder has no subfolders", "{refused}");
    let explicit = execute(&mut h, "folder.expandAll", json!({"kind": "local", "path": child}));
    assert_eq!(explicit["ok"], true, "an explicitly named empty Local folder remains valid: {explicit}");
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn local_branch_command_keeps_literal_backslashes_distinct_from_nested_folders() {
    let root = std::env::temp_dir().join(format!("still being listed-lc-local-backslash-{}", std::process::id()));
    let literal = root.join(r"a\b");
    let nested = root.join("a").join("b");
    let missing_alias = root.join(r"missing\branch");
    let pending_named = root.join("still being listed in Local");
    std::fs::create_dir_all(literal.join("literal-child")).unwrap();
    std::fs::create_dir_all(nested.join("nested-child")).unwrap();

    let catalog_path = nested.join("imported").join("photo.jpg").to_string_lossy().replace('\\', "/");
    let alias_path = root.join("missing/branch/imported/photo.jpg").to_string_lossy().into_owned();
    let pending_named_path = pending_named.join("photo.jpg").to_string_lossy().into_owned();
    let mut h = start(library(&[
        (&catalog_path, &[], "2025-01-05T10:00:00"),
        (&alias_path, &[], "2025-01-05T10:00:00"),
        (&pending_named_path, &[], "2025-01-05T10:00:00"),
    ]));
    h.app.run("local.addRoot", json!({"path": root})).unwrap();
    let catalog = h.app.run("folder.collapseAll", json!({"kind": "libraryFolder", "path": literal})).unwrap();
    assert_eq!(catalog["kind"], "libraryFolder", "the catalog has an alias for the same spelling");
    let r = execute(&mut h, "folder.expandAll", json!({"path": format!("{}/", literal.display())}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["kind"], "local", "a native Local match takes precedence over the catalog alias");
    click(&mut h, &toggle("folder", root.display()), false);
    let literal_child = format!("source:local:{}", literal.join("literal-child").display());
    assert!(h.step_until(T, |h| has(h, &literal_child)), "the literal row was expanded");
    click(&mut h, &toggle("folder", root.join("a").display()), false);
    h.settle(T);
    assert!(has(&h, &format!("source:local:{}", nested.display())), "the distinct nested row is visible");
    assert!(!has(&h, &format!("source:local:{}", nested.join("nested-child").display())), "the nested row stayed closed");
    let absent = execute(&mut h, "folder.expandAll", json!({"path": missing_alias}));
    assert_eq!(absent["ok"], false, "a catalog alias must not stand in for a missing native folder: {absent}");
    let error = h.app.run("folder.expandAll", json!({"path": pending_named})).unwrap_err();
    assert!(error.contains("has no subfolders"), "a path containing the pending message is still a permanent refusal: {error}");
    let _ = std::fs::remove_dir_all(&root);
}
