//! The Keyword List in the right panel's Keywords (Lightroom Classic's Keyword List panel),
//! driven through the control channel.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// The demo library in the Library grid with the Keywords panel open, two photos selected.
fn keywords_panel() -> (Headless, Vec<u64>) {
    keywords_panel_at([1400.0, 1000.0])
}

/// [`keywords_panel`] in a window of `size` (tall enough, every keyword row is on screen).
fn keywords_panel_at(size: [f32; 2]) -> (Headless, Vec<u64>) {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, size, 1.0);
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
    for (method, params) in [
        ("ui.set", json!({"view": "photoGrid", "right": "keywords"})),
        ("engine.execute", json!({"command": "library.select", "params": {"ids": ids}})),
    ] {
        let r = h.request(method, params, T);
        assert_eq!(r["ok"], true, "{r}");
    }
    h.settle(SETTLE);
    (h, ids)
}

fn run(h: &mut Headless, command: &str, params: serde_json::Value) -> serde_json::Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    h.settle(SETTLE);
    r
}

fn ask(h: &mut Headless, method: &str, params: serde_json::Value) {
    let r = h.request(method, params.clone(), T);
    assert_eq!(r["ok"], true, "{method} {params}: {r}");
    h.settle(SETTLE);
}

fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

fn keywords_of(h: &Headless, id: u64) -> Vec<String> {
    h.app.session.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().meta.keywords.clone()
}

/// The list shows every keyword with its photo count, a keyword without photos too; the triangle
/// opens a level.
#[test]
fn the_keyword_list_shows_every_keyword() {
    let (mut h, _) = keywords_panel();
    run(&mut h, "keyword.create", json!({"name": "Weddings", "parent": "Events"}));
    assert!(has(&h, "keywordRow:Events"), "a keyword with no photos is listed");
    assert!(!has(&h, "keywordRow:Events|Weddings"), "inside a closed level");
    assert!(!listed(&mut h).contains(&"Events|Weddings".to_string()), "not listed (rather than out of view)");
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordRowToggle:Events"}));
    assert!(has(&h, "keywordRow:Events|Weddings"));
    assert!(has(&h, "keywordCount:mountains"), "photo counts are shown");
}

/// The tick box gives the keyword to every selected photo, then takes it away; with only some of
/// them having it, a click gives it to all.
#[test]
fn the_tick_box_gives_a_keyword_to_the_selection() {
    let (mut h, ids) = keywords_panel();
    run(&mut h, "keyword.create", json!({"name": "Weddings"}));
    // the demo has many keywords: find it with the filter box
    ask(&mut h, "ui.clickWidget", json!({"id": "field:keywordFilter"}));
    ask(&mut h, "ui.text", json!({"text": "wedd"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordCheck:Weddings"}));
    assert!(ids.iter().all(|id| keywords_of(&h, *id).contains(&"Weddings".to_string())), "given to both");
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordCheck:Weddings"}));
    assert!(ids.iter().all(|id| !keywords_of(&h, *id).contains(&"Weddings".to_string())), "taken from both");
    run(&mut h, "photo.setMeta", json!({"ids": [ids[0]], "addKeywords": ["Weddings"]}));
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordCheck:Weddings"}));
    assert!(ids.iter().all(|id| keywords_of(&h, *id).contains(&"Weddings".to_string())), "some had it: now all do");
}

/// Typing in the filter box keeps the keywords whose name holds the text, with their parents.
#[test]
fn the_filter_box_narrows_the_list() {
    let (mut h, _) = keywords_panel();
    run(&mut h, "keyword.create", json!({"name": "Weddings", "parent": "Events"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "field:keywordFilter"}));
    ask(&mut h, "ui.text", json!({"text": "wed"}));
    let rows: Vec<String> = h.app.widgets.iter().filter_map(|(w, _)| w.strip_prefix("keywordRow:").map(str::to_string)).collect();
    assert_eq!(rows, ["Events", "Events|Weddings"]);
}

/// The arrow on a row shows the photos with that keyword.
#[test]
fn the_arrow_shows_the_photos_with_the_keyword() {
    // (the Keywords box is taller than it was, so the window is too: the list's rows are in sight)
    let (mut h, _) = keywords_panel_at([1400.0, 1160.0]);
    ask(&mut h, "ui.hoverWidget", json!({"id": "keywordRow:mountains"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordShow:mountains"}));
    assert_eq!(h.app.session.filter.keyword.as_deref(), Some("mountains"));
}

/// Hover `id` and wait for a tooltip holding `text` (tooltips wait for the pointer to rest).
fn hover_says(h: &mut Headless, id: &str, text: &str) -> bool {
    ask(h, "ui.hoverWidget", json!({"id": id}));
    h.step_until(Duration::from_secs(5), |h| h.painted_text().iter().any(|t| t.contains(text)))
}

/// The tick box says what it does to the selected photos (give the keyword, or take it away once
/// they all have it), and with no photo selected says what to do first.
#[test]
fn the_tick_box_says_what_it_does_to_the_selection() {
    let (mut h, _) = keywords_panel();
    run(&mut h, "keyword.create", json!({"name": "Weddings"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "field:keywordFilter"}));
    ask(&mut h, "ui.text", json!({"text": "wedd"}));
    assert!(hover_says(&mut h, "keywordCheck:Weddings", "Add Weddings to the selected photos (2)"), "{:?}", h.painted_text());
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordCheck:Weddings"}));
    assert!(hover_says(&mut h, "keywordCheck:Weddings", "Take Weddings off the selected photos (2)"), "{:?}", h.painted_text());
    run(&mut h, "library.select", json!({"ids": []}));
    assert!(hover_says(&mut h, "keywordCheck:Weddings", "Select photos to tick"), "{:?}", h.painted_text());
}

/// The count in the tick box's words is the photos the click reaches: each once, those the
/// library has. A selection naming a photo twice, or one that is gone (an undone virtual copy),
/// doesn't count them, and with none left the box says what to do first.
#[test]
fn the_tick_box_counts_only_the_existing_distinct_selected_photos() {
    let (mut h, ids) = keywords_panel();
    run(&mut h, "keyword.create", json!({"name": "Weddings"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "field:keywordFilter"}));
    ask(&mut h, "ui.text", json!({"text": "wedd"}));
    let gone = lightcraft_catalog::PhotoId(9_999_999);
    let first = lightcraft_catalog::PhotoId(ids[0]);
    h.app.session.selection.ids = vec![first, first, gone];
    h.settle(SETTLE);
    assert!(hover_says(&mut h, "keywordCheck:Weddings", "Add Weddings to the selected photos (1)"), "{:?}", h.painted_text());
    h.app.session.selection.ids = vec![gone];
    h.app.session.selection.active = None;
    h.settle(SETTLE);
    assert!(hover_says(&mut h, "keywordCheck:Weddings", "Select photos to tick"), "{:?}", h.painted_text());
}

fn find(h: &mut Headless, text: &str) {
    ask(h, "ui.clickWidget", json!({"id": "field:keywordFilter"}));
    ask(h, "ui.key", json!({"key": "A", "cmd": true}));
    ask(h, "ui.text", json!({"text": text}));
}

fn info(h: &mut Headless, keyword: &str) -> serde_json::Value {
    h.app.session.execute("keyword.info", &json!({"keyword": keyword})).unwrap_or(serde_json::Value::Null)
}

/// The + button creates a keyword (Create Keyword Tag): inside the keyword picked in the list, with
/// synonyms, and given to the selected photos when asked; Return creates it.
#[test]
fn plus_creates_a_keyword_inside_the_picked_one() {
    let (mut h, ids) = keywords_panel();
    find(&mut h, "mountains");
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordRow:mountains"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordList:create"}));
    assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::KeywordTag { editing: None, .. })), "{:?}", h.app.ui.dialog);
    ask(&mut h, "ui.text", json!({"text": "Alps"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "field:keywordSynonyms"}));
    ask(&mut h, "ui.text", json!({"text": "peaks, summits"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "check:keywordAddToSelected"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "field:keywordTagName"}));
    ask(&mut h, "ui.key", json!({"key": "Enter"}));
    assert_eq!(h.app.ui.dialog, None);
    let i = info(&mut h, "mountains|Alps");
    assert_eq!((i["listed"].as_bool(), i["synonyms"].clone()), (Some(true), json!(["peaks", "summits"])), "{i}");
    assert!(ids.iter().all(|id| keywords_of(&h, *id).contains(&"mountains|Alps".to_string())), "given to the selection");
}

/// Double-clicking a keyword edits it (Edit Keyword Tag): the dialog shows what it is, and a new
/// name and an option change apply together, in one undo step.
#[test]
fn double_clicking_a_keyword_edits_it() {
    let (mut h, _) = keywords_panel();
    run(&mut h, "keyword.create", json!({"name": "Weddings", "synonyms": ["marriage"]}));
    find(&mut h, "wedd");
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordRow:Weddings", "count": 2}));
    let Some(crate::state::Dialog::KeywordTag { editing, name, synonyms, .. }) = h.app.ui.dialog.clone() else { panic!("{:?}", h.app.ui.dialog) };
    assert_eq!((editing.as_deref(), name.as_str(), synonyms.as_str()), (Some("Weddings"), "Weddings", "marriage"));
    let undo = h.app.session.undo.len();
    ask(&mut h, "ui.text", json!({"text": "Marriages"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "check:keywordIncludeOnExport"}));
    ask(&mut h, "ui.dialog.confirm", json!({}));
    let i = info(&mut h, "Marriages");
    assert_eq!((i["includeOnExport"].as_bool(), i["synonyms"].clone()), (Some(false), json!(["marriage"])), "{i}");
    assert_eq!(h.app.session.undo.len(), undo + 1, "one undo step");
}

/// ⌘⇧K (Ctrl+Shift+K) is Edit Keywords: it shows the Keywords panel with its Keyword List open,
/// and the keyword picked there opens in Edit Keyword Tag.
#[test]
fn cmd_shift_k_edits_the_picked_keyword() {
    let (mut h, _) = keywords_panel();
    run(&mut h, "keyword.create", json!({"name": "Weddings", "synonyms": ["marriage"]}));
    find(&mut h, "wedd");
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordRow:Weddings"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "section:keywordList"}));
    assert!(h.app.ui.section_folded("keywordList"));
    // (K closes the panel; ui.set would reset the pick, which is not saved)
    ask(&mut h, "ui.key", json!({"key": "K"}));
    assert_eq!(h.app.ui.right, crate::state::RightPanel::None, "the panel is closed");
    ask(&mut h, "ui.key", json!({"key": "K", "cmd": true, "shift": true}));
    assert_eq!(h.app.ui.right, crate::state::RightPanel::Keywords, "the Keywords panel");
    assert!(!h.app.ui.section_folded("keywordList"), "the Keyword List is open");
    let Some(crate::state::Dialog::KeywordTag { editing, name, synonyms, .. }) = h.app.ui.dialog.clone() else { panic!("{:?}", h.app.ui.dialog) };
    assert_eq!((editing.as_deref(), name.as_str(), synonyms.as_str()), (Some("Weddings"), "Weddings", "marriage"));
    ask(&mut h, "ui.dialog.cancel", json!({}));
    ask(&mut h, "ui.key", json!({"key": "K", "cmd": true, "shift": true}));
    assert_eq!(h.app.ui.right, crate::state::RightPanel::Keywords, "pressed again: the panel stays");
    assert!(matches!(&h.app.ui.dialog, Some(crate::state::Dialog::KeywordTag { editing: Some(k), .. }) if k == "Weddings"), "{:?}", h.app.ui.dialog);
}

/// With no keyword picked in the Keyword List, or with the picked one deleted, ⌘⇧K shows the
/// Keywords panel and its list and opens no dialog.
#[test]
fn cmd_shift_k_without_a_picked_keyword_opens_no_dialog() {
    let (mut h, _) = keywords_panel();
    ask(&mut h, "ui.set", json!({"right": "none"}));
    ask(&mut h, "ui.key", json!({"key": "K", "cmd": true, "shift": true}));
    assert_eq!(h.app.ui.right, crate::state::RightPanel::Keywords, "the Keywords panel");
    assert!(has(&h, "field:keywordFilter"), "the Keyword List is shown");
    assert_eq!(h.app.ui.dialog, None, "nothing picked");
    run(&mut h, "keyword.create", json!({"name": "Weddings"}));
    find(&mut h, "wedd");
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordRow:Weddings"}));
    run(&mut h, "keyword.delete", json!({"keyword": "Weddings"}));
    ask(&mut h, "ui.key", json!({"key": "K", "cmd": true, "shift": true}));
    assert_eq!(h.app.ui.dialog, None, "the picked keyword is gone");
}

/// A keyword picked in one library is not picked in the next one opened, even when that library
/// has a keyword at the same path: ⌘⇧K there opens no dialog.
#[test]
fn opening_another_library_drops_the_picked_keyword() {
    let dir = std::env::temp_dir().join(format!("lc-ui-keyword-list-switch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.open_library(dir.join("first"), false).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    ask(&mut h, "ui.set", json!({"view": "photoGrid", "right": "keywords"}));
    run(&mut h, "keyword.create", json!({"name": "Weddings"}));
    h.app.ui.keyword_list_selected = Some("Weddings".into());
    let r = h.app.run("app.openLibrary", json!({"path": dir.join("second").to_string_lossy()}));
    assert!(r.is_ok(), "{r:?}");
    h.settle(SETTLE);
    run(&mut h, "keyword.create", json!({"name": "Weddings"}));
    ask(&mut h, "ui.key", json!({"key": "K", "cmd": true, "shift": true}));
    assert_eq!(h.app.ui.keyword_list_selected, None, "nothing is picked in the second library");
    assert_eq!(h.app.ui.dialog, None, "no dialog opens");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The − button deletes the picked keyword after asking how many photos lose it; Cancel keeps it, and undo
/// brings a deleted one back.
#[test]
fn minus_deletes_a_keyword_after_asking() {
    let (mut h, _) = keywords_panel();
    find(&mut h, "mountains");
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordRow:mountains"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordList:delete"}));
    assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::DeleteKeyword { .. })), "{:?}", h.app.ui.dialog);
    ask(&mut h, "ui.dialog.cancel", json!({}));
    assert!(h.app.session.catalog.has_keyword("mountains"), "Cancel kept it");
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordList:delete"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "button:dialogOk"}));
    assert!(!h.app.session.catalog.has_keyword("mountains"));
    run(&mut h, "edit.undo", json!({}));
    assert!(h.app.session.catalog.has_keyword("mountains"));
}

/// Creating a keyword that exists says so, and the dialog stays open with what was typed.
#[test]
fn creating_a_keyword_that_exists_keeps_the_dialog() {
    let (mut h, _) = keywords_panel();
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordList:create"}));
    ask(&mut h, "ui.text", json!({"text": "mountains"}));
    ask(&mut h, "ui.key", json!({"key": "Enter"}));
    assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::KeywordTag { .. })), "still open");
    assert!(h.app.ui.toast.as_ref().is_some_and(|t| t.0.contains("already")), "{:?}", h.app.ui.toast);
}

/// Create Keyword Tag and Edit Keyword Tag refuse a name ending in `*` (at any level) and stay
/// open with what was typed; nothing is created or renamed.
#[test]
fn keyword_tag_dialogs_refuse_a_name_ending_in_an_asterisk() {
    let (mut h, _) = keywords_panel();
    for typed in ["travel*", "places|rome*"] {
        ask(&mut h, "ui.clickWidget", json!({"id": "keywordList:create"}));
        ask(&mut h, "ui.text", json!({"text": typed}));
        ask(&mut h, "ui.key", json!({"key": "Enter"}));
        assert!(matches!(&h.app.ui.dialog, Some(crate::state::Dialog::KeywordTag { name, .. }) if name == typed), "{typed}: {:?}", h.app.ui.dialog);
        assert!(h.app.ui.toast.as_ref().is_some_and(|t| t.0.contains("can't end in “*”")), "{typed}: {:?}", h.app.ui.toast);
        assert!(!h.app.session.catalog.has_keyword(typed), "{typed}");
        ask(&mut h, "ui.dialog.cancel", json!({}));
    }
    find(&mut h, "mountains");
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordRow:mountains", "count": 2}));
    assert!(matches!(&h.app.ui.dialog, Some(crate::state::Dialog::KeywordTag { editing: Some(_), .. })), "{:?}", h.app.ui.dialog);
    ask(&mut h, "ui.text", json!({"text": "mountains*"}));
    ask(&mut h, "ui.key", json!({"key": "Enter"}));
    assert!(h.app.ui.toast.as_ref().is_some_and(|t| t.0.contains("“mountains*”")), "{:?}", h.app.ui.toast);
    assert!(matches!(&h.app.ui.dialog, Some(crate::state::Dialog::KeywordTag { editing: Some(_), .. })), "still open: {:?}", h.app.ui.dialog);
    assert!(h.app.session.catalog.has_keyword("mountains") && !h.app.session.catalog.has_keyword("mountains*"));
}

/// The keyword painter refuses a new keyword ending in `*` and says why, without starting to paint;
/// a keyword the library has paints as before.
#[test]
fn the_keyword_painter_refuses_a_name_ending_in_an_asterisk() {
    let (mut h, _) = keywords_panel();
    for typed in ["travel*", "places|rome*"] {
        let r = h.request("engine.execute", json!({"command": "tool.keywordPainter", "params": {"keyword": typed}}), T);
        h.settle(SETTLE);
        assert!(r["ok"] == false && r["error"].as_str().is_some_and(|e| e.contains("can't end in “*”")), "{typed}: {r}");
        assert_eq!(h.app.ui.keyword_painter, None, "{typed}: not painting");
        assert!(h.app.ui.toast.as_ref().is_some_and(|t| t.0.contains("can't end in “*”")), "{typed}: {:?}", h.app.ui.toast);
    }
    run(&mut h, "tool.keywordPainter", json!({"keyword": "mountains"}));
    assert_eq!(h.app.ui.keyword_painter.as_deref(), Some("mountains"));
}

/// A keyword's context menu: create a keyword inside it, edit it, make it where new keywords go
/// (marked in the list), and purge the keywords no photo has.
#[test]
fn a_keywords_menu_offers_its_actions() {
    let (mut h, _) = keywords_panel();
    run(&mut h, "keyword.create", json!({"name": "Weddings", "parent": "Events"}));
    find(&mut h, "events");
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordRow:Events", "button": "right"}));
    for item in ["create", "edit", "defaultParent", "purge", "delete"] {
        assert!(has(&h, &format!("keywordMenu:{item}")), "{item}");
    }
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordMenu:defaultParent"}));
    assert_eq!(h.app.session.catalog.default_keyword_parent().as_deref(), Some("Events"));
    assert!(has(&h, "keywordDefault:Events"), "the list marks where new keywords go");
    // Create inside it
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordRow:Events", "button": "right"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordMenu:create"}));
    let Some(crate::state::Dialog::KeywordTag { parent, inside, .. }) = h.app.ui.dialog.clone() else { panic!("{:?}", h.app.ui.dialog) };
    assert_eq!((parent.as_deref(), inside), (Some("Events"), true));
    ask(&mut h, "ui.dialog.cancel", json!({}));
    // Purge: Events|Weddings and Events have no photos
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordRow:Events", "button": "right"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordMenu:purge"}));
    assert!(!h.app.session.catalog.has_keyword("Events"));
    assert_eq!(h.app.session.catalog.default_keyword_parent(), None, "gone with it");
}

/// ⌘⌥⇧K (Ctrl+Alt+Shift+K) is Set Keyword Shortcut: it asks for keywords with commas between
/// them, showing the ones set before; ⇧K then adds them to the selected photos, and takes them off
/// when every selected photo has them.
#[test]
fn cmd_alt_shift_k_sets_the_keyword_shortcut_and_shift_k_toggles_it() {
    let (mut h, ids) = keywords_panel();
    ask(&mut h, "ui.key", json!({"key": "K", "cmd": true, "alt": true, "shift": true}));
    let Some(crate::state::Dialog::TextPrompt { command, value, .. }) = h.app.ui.dialog.clone() else { panic!("{:?}", h.app.ui.dialog) };
    assert_eq!((command.as_str(), value.as_str()), ("keyword.setShortcut", ""));
    ask(&mut h, "ui.text", json!({"text": "Weddings, beach"}));
    ask(&mut h, "ui.key", json!({"key": "Enter"}));
    assert_eq!(h.app.ui.dialog, None);
    let shortcut = h.app.session.catalog.keyword_shortcut();
    assert!(shortcut.len() == 2 && shortcut[0].eq_ignore_ascii_case("beach") && shortcut[1] == "Weddings", "{shortcut:?}");
    ask(&mut h, "ui.key", json!({"key": "K", "shift": true}));
    for id in &ids {
        let k = keywords_of(&h, *id);
        assert!(k.contains(&"Weddings".to_string()) && k.iter().any(|x| x.eq_ignore_ascii_case("beach")), "{k:?}");
    }
    ask(&mut h, "ui.key", json!({"key": "K", "shift": true}));
    for id in &ids {
        let k = keywords_of(&h, *id);
        assert!(!k.contains(&"Weddings".to_string()) && !k.iter().any(|x| x.eq_ignore_ascii_case("beach")), "taken off again: {k:?}");
    }
    ask(&mut h, "ui.key", json!({"key": "K", "cmd": true, "alt": true, "shift": true}));
    assert!(
        matches!(&h.app.ui.dialog, Some(crate::state::Dialog::TextPrompt { value, .. }) if value.eq_ignore_ascii_case("beach, Weddings")),
        "{:?}",
        h.app.ui.dialog
    );
}

/// A keyword's Use This as Keyword Shortcut makes it the keyword shortcut, and the list marks the
/// keywords of the keyword shortcut with a +.
#[test]
fn the_keyword_list_sets_and_marks_the_keyword_shortcut() {
    let (mut h, _) = keywords_panel();
    run(&mut h, "keyword.create", json!({"name": "Weddings"}));
    find(&mut h, "wedd");
    assert!(!has(&h, "keywordShortcut:Weddings"));
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordRow:Weddings", "button": "right"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordMenu:useAsShortcut"}));
    assert_eq!(h.app.session.catalog.keyword_shortcut(), ["Weddings"]);
    assert!(has(&h, "keywordShortcut:Weddings"), "the + after the name");
    run(&mut h, "keyword.setShortcut", json!({"keywords": "harbor"}));
    assert!(!has(&h, "keywordShortcut:Weddings"), "no longer in the keyword shortcut");
}

/// A name too long for its row is cut short before the dot and the +, so both stay clear of the
/// Show photos arrow.
#[test]
fn a_long_keyword_name_leaves_room_for_its_marks() {
    let (mut h, _) = keywords_panel();
    let name = "Weddings and receptions at the harbor in the summer of the year before last";
    run(&mut h, "keyword.create", json!({"name": name}));
    run(&mut h, "keyword.setDefaultParent", json!({"keyword": name}));
    run(&mut h, "keyword.setShortcut", json!({"keywords": [name]}));
    find(&mut h, "receptions");
    let arrow = rect(&h, &format!("keywordShow:{name}"));
    for mark in ["keywordDefault", "keywordShortcut"] {
        let r = rect(&h, &format!("{mark}:{name}"));
        assert!(r.right() <= arrow.left(), "{mark} {r:?} runs into the arrow {arrow:?}");
    }
}

/// A right-click at the thumbnail's centre: the photo menu is the framework's, and opens from a real pointer press.
fn right_click_thumb(h: &mut Headless, id: u64) {
    let at = center(h, &format!("thumb:{id}"));
    ask(h, "ui.click", json!({"x": at.x, "y": at.y, "button": "right"}));
}

/// With a keyword shortcut set, a photo's context menu offers Add Keyword with its keywords, which
/// gives them to the selected photos; with none it offers nothing.
#[test]
fn a_photos_menu_adds_the_keyword_shortcut() {
    let (mut h, ids) = keywords_panel();
    right_click_thumb(&mut h, ids[0]);
    assert!(!has(&h, "button:contextAddKeywordShortcut"), "no keyword shortcut");
    ask(&mut h, "ui.key", json!({"key": "Escape"}));
    // (the closed framework menu fades out for a few frames; a right-click on it meanwhile does not reopen it)
    for _ in 0..20 {
        h.step();
    }
    run(&mut h, "keyword.setShortcut", json!({"keywords": "Weddings, Events|Ceremony"}));
    right_click_thumb(&mut h, ids[0]);
    ask(&mut h, "ui.clickWidget", json!({"id": "button:contextAddKeywordShortcut"}));
    for id in &ids {
        let k = keywords_of(&h, *id);
        assert!(k.contains(&"Weddings".to_string()) && k.contains(&"Events|Ceremony".to_string()), "{k:?}");
    }
}

fn center(h: &Headless, id: &str) -> egui::Pos2 {
    h.app.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| r.center()).unwrap_or_else(|| panic!("no {id} on screen"))
}

/// Drag the widget `from` and drop it on the widget `onto`.
fn drag(h: &mut Headless, from: &str, onto: &str) {
    let to = center(h, onto);
    ask(h, "ui.dragWidget", json!({"id": from, "toX": to.x, "toY": to.y, "steps": 12}));
}

/// Dragging a keyword onto another nests it there, with its photos; dropping it on the Keyword
/// List's title takes it back to the top level.
#[test]
fn dragging_a_keyword_nests_it_and_back() {
    let (mut h, ids) = keywords_panel_at([1400.0, 2400.0]);
    run(&mut h, "photo.setMeta", json!({"ids": [ids[0]], "keywords": ["Lisbon"]}));
    run(&mut h, "keyword.create", json!({"name": "Portugal"}));
    drag(&mut h, "keywordRow:Lisbon", "keywordRow:Portugal");
    assert_eq!(keywords_of(&h, ids[0]), ["Portugal|Lisbon"]);
    assert!(h.app.ui.dragging_keyword.is_none(), "the drag ended");
    assert!(has(&h, "keywordRow:Portugal|Lisbon"), "Portugal opened to show it");
    drag(&mut h, "keywordRow:Portugal|Lisbon", "keywordList:topLevel");
    assert_eq!(keywords_of(&h, ids[0]), ["Lisbon"]);
}

/// A keyword can't be dropped inside itself or one of its own children: nothing changes.
#[test]
fn a_keyword_cant_be_dropped_inside_itself() {
    let (mut h, ids) = keywords_panel_at([1400.0, 2400.0]);
    run(&mut h, "photo.setMeta", json!({"ids": [ids[0]], "keywords": ["Portugal|Lisbon"]}));
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordRowToggle:Portugal"}));
    let undo = h.app.session.undo.len();
    drag(&mut h, "keywordRow:Portugal", "keywordRow:Portugal|Lisbon");
    assert_eq!((keywords_of(&h, ids[0]), h.app.session.undo.len()), (vec!["Portugal|Lisbon".to_string()], undo));
    assert_eq!(h.app.ui.dialog, None);
    assert_eq!(h.app.ui.toast, None, "not even tried: no error to show");
}

/// Dropping a keyword where one of that name is already (Italy has a Rome) asks before merging
/// the two; Merge does it.
#[test]
fn dropping_onto_a_taken_name_asks_before_merging() {
    let (mut h, ids) = keywords_panel_at([1400.0, 2400.0]);
    run(&mut h, "photo.setMeta", json!({"ids": [ids[0]], "keywords": ["Rome"]}));
    run(&mut h, "photo.setMeta", json!({"ids": [ids[1]], "keywords": ["Italy|Rome"]}));
    drag(&mut h, "keywordRow:Rome", "keywordRow:Italy");
    assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::MoveKeyword { .. })), "{:?}", h.app.ui.dialog);
    assert_eq!(keywords_of(&h, ids[0]), ["Rome"], "nothing yet");
    ask(&mut h, "ui.clickWidget", json!({"id": "button:dialogOk"}));
    assert_eq!((keywords_of(&h, ids[0]), keywords_of(&h, ids[1])), (vec!["Italy|Rome".to_string()], vec!["Italy|Rome".to_string()]));
}

/// Photos dragged from the grid onto a keyword get it.
#[test]
fn dropping_photos_on_a_keyword_tags_them() {
    let (mut h, ids) = keywords_panel_at([1400.0, 2400.0]);
    run(&mut h, "keyword.create", json!({"name": "Portugal"}));
    drag(&mut h, &format!("thumb:{}", ids[0]), "keywordRow:Portugal");
    assert!(ids.iter().all(|id| keywords_of(&h, *id).contains(&"Portugal".to_string())), "the selection got it");
    assert!(h.app.ui.dragging_photos.is_none());
}

fn rect(h: &Headless, id: &str) -> egui::Rect {
    h.app.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("no {id}"))
}

/// A drop lands only on what is shown: with the list scrolled so that its title is hidden under
/// the top bar, a keyword released over the top bar stays where it is.
#[test]
fn drops_land_only_on_what_is_shown() {
    let (mut h, ids) = keywords_panel_at([1400.0, 700.0]);
    run(&mut h, "photo.setMeta", json!({"ids": [ids[0]], "keywords": ["aaa|zz"]}));
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordRowToggle:aaa"}));
    let title = rect(&h, "keywordList:topLevel");
    ask(&mut h, "ui.hoverWidget", json!({"id": "keywordRow:aaa"}));
    ask(&mut h, "ui.scroll", json!({"dx": 0, "dy": -(title.top() - 20.0)}));
    let title = rect(&h, "keywordList:topLevel");
    let hidden = egui::pos2(title.center().x, title.top() + 8.0);
    assert!(hidden.y < 44.0 && title.contains(hidden), "the title's top is under the top bar: {title:?}");
    let row = rect(&h, "keywordRow:aaa|zz");
    assert!(row.top() > 44.0, "the row is shown: {row:?}");
    ask(&mut h, "ui.dragWidget", json!({"id": "keywordRow:aaa|zz", "toX": hidden.x, "toY": hidden.y, "steps": 12}));
    assert_eq!(keywords_of(&h, ids[0]), ["aaa|zz"], "not moved to the top level");
}

/// With no photo selected the Keyword List is still there, to create and organize keywords; its
/// tick boxes wait for a selection.
#[test]
fn the_keyword_list_needs_no_selection() {
    let (mut h, _) = keywords_panel();
    run(&mut h, "library.select", json!({"ids": []}));
    assert!(has(&h, "keywordList:topLevel") && has(&h, "keywordList:create"), "the list is shown");
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordList:create"}));
    ask(&mut h, "ui.text", json!({"text": "Weddings"}));
    ask(&mut h, "ui.key", json!({"key": "Enter"}));
    assert!(h.app.session.catalog.has_keyword("Weddings"), "and creates keywords");
}

/// Return in the Synonyms field creates the keyword too, as from the name.
#[test]
fn return_in_synonyms_creates_the_keyword() {
    let (mut h, _) = keywords_panel();
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordList:create"}));
    ask(&mut h, "ui.text", json!({"text": "Weddings"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "field:keywordSynonyms"}));
    ask(&mut h, "ui.text", json!({"text": "marriage"}));
    ask(&mut h, "ui.key", json!({"key": "Enter"}));
    assert_eq!(h.app.ui.dialog, None);
    assert_eq!(info(&mut h, "Weddings")["synonyms"], json!(["marriage"]));
}

/// The picked keyword and the open levels follow a rename or a move made in the list: renamed,
/// Events stays open and picked; dropped into Portugal, Lisbon stays in sight and picked.
#[test]
fn the_list_follows_its_keywords() {
    let (mut h, ids) = keywords_panel_at([1400.0, 2400.0]);
    run(&mut h, "keyword.create", json!({"name": "Weddings", "parent": "Events"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordRowToggle:Events"}));
    // a moment later: the triangle's click and the row's two aren't a triple click
    for _ in 0..40 {
        h.step();
    }
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordRow:Events", "count": 2}));
    ask(&mut h, "ui.text", json!({"text": "Occasions"}));
    ask(&mut h, "ui.key", json!({"key": "Enter"}));
    assert!(has(&h, "keywordRow:Occasions|Weddings"), "still open");
    assert_eq!(h.app.ui.keyword_list_selected.as_deref(), Some("Occasions"), "still picked");
    run(&mut h, "photo.setMeta", json!({"ids": [ids[0]], "keywords": ["Lisbon"]}));
    run(&mut h, "keyword.create", json!({"name": "Portugal", "parent": null}));
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordRow:Lisbon"}));
    drag(&mut h, "keywordRow:Lisbon", "keywordRow:Portugal");
    assert!(has(&h, "keywordRow:Portugal|Lisbon"), "its new parent opened");
    assert_eq!(h.app.ui.keyword_list_selected.as_deref(), Some("Portugal|Lisbon"));
}

/// Renamed from the sidebar's Keywords menu, a keyword takes the list's pick and open level with it,
/// as it does when renamed in the list.
#[test]
fn the_list_follows_a_keyword_renamed_from_the_sidebar() {
    let (mut h, _) = keywords_panel_at([1400.0, 2400.0]);
    run(&mut h, "keyword.create", json!({"name": "Weddings", "parent": "Events"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordRowToggle:Events"}));
    // a moment later: the triangle's click and the row's aren't a double click
    for _ in 0..40 {
        h.step();
    }
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordRow:Events|Weddings"}));
    h.app.ui.dialog = Some(crate::state::Dialog::RenameKeyword { from: "Events".into(), to: "Occasions".into() });
    h.settle(SETTLE);
    ask(&mut h, "ui.dialog.confirm", json!({}));
    assert!(!h.app.session.catalog.has_keyword("Events"), "renamed");
    assert!(has(&h, "keywordRow:Occasions|Weddings"), "still open");
    let picked = h.app.ui.keyword_list_selected.clone();
    assert!(picked.as_deref().is_some_and(|k| h.app.session.catalog.has_keyword(k)), "still picked: {picked:?}");
}

/// Merged into another keyword from the sidebar's Keywords menu, a keyword takes the list's pick and
/// open level with it.
#[test]
fn the_list_follows_a_keyword_merged_from_the_sidebar() {
    let (mut h, _) = keywords_panel_at([1400.0, 2400.0]);
    run(&mut h, "keyword.create", json!({"name": "Weddings", "parent": "Events"}));
    run(&mut h, "keyword.create", json!({"name": "Occasions", "parent": null}));
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordRowToggle:Events"}));
    // a moment later: the triangle's click and the row's aren't a double click
    for _ in 0..40 {
        h.step();
    }
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordRow:Events|Weddings"}));
    h.app.ui.dialog = Some(crate::state::Dialog::MergeKeywords { from: vec!["Events".into()], into: "Occasions".into() });
    h.settle(SETTLE);
    ask(&mut h, "ui.dialog.confirm", json!({}));
    assert!(!h.app.session.catalog.has_keyword("Events"), "merged");
    assert!(has(&h, "keywordRow:Occasions|Weddings"), "still open");
    assert_eq!(h.app.ui.keyword_list_selected.as_deref(), Some("Occasions|Weddings"), "still picked");
}

/// Press at `from`, move in steps to `to` (each a frame), without releasing.
fn press_and_move(h: &mut Headless, from: egui::Pos2, to: egui::Pos2) {
    let press = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    h.events.extend([egui::Event::PointerMoved(from), press(from, true)]);
    h.step();
    for i in 1..=8 {
        h.events.push(egui::Event::PointerMoved(from + (to - from) * (i as f32 / 8.0)));
        h.step();
    }
}

fn release(h: &mut Headless, at: egui::Pos2) {
    h.events.push(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
    h.settle(SETTLE);
}

/// Esc gives up a keyword drag: released on another keyword afterwards, it stays where it is.
#[test]
fn escape_gives_up_a_keyword_drag() {
    let (mut h, ids) = keywords_panel_at([1400.0, 2400.0]);
    run(&mut h, "photo.setMeta", json!({"ids": [ids[0]], "keywords": ["Lisbon"]}));
    run(&mut h, "keyword.create", json!({"name": "Portugal", "parent": null}));
    let (from, to) = (center(&h, "keywordRow:Lisbon"), center(&h, "keywordRow:Portugal"));
    press_and_move(&mut h, from, to);
    assert_eq!(h.app.ui.dragging_keyword.as_deref(), Some("Lisbon"), "dragging");
    h.events.push(egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
    h.step();
    assert_eq!(h.app.ui.dragging_keyword, None, "given up");
    release(&mut h, to);
    assert_eq!(keywords_of(&h, ids[0]), ["Lisbon"]);
}

/// A drag ends with the button's release even when the Keyword List went away meanwhile (another
/// panel opened): it doesn't linger to the next time the list is shown.
#[test]
fn a_keyword_drag_ends_without_the_list() {
    let (mut h, _) = keywords_panel_at([1400.0, 2400.0]);
    let from = center(&h, "keywordRow:mountains");
    press_and_move(&mut h, from, from + egui::vec2(-300.0, 0.0));
    assert_eq!(h.app.ui.dragging_keyword.as_deref(), Some("mountains"));
    h.app.ui.right = crate::state::RightPanel::Info;
    h.step();
    release(&mut h, from + egui::vec2(-300.0, 0.0));
    assert_eq!(h.app.ui.dragging_keyword, None);
}

/// Pressing on a tick box and moving doesn't pick the keyword up.
#[test]
fn a_tick_box_doesnt_start_a_drag() {
    let (mut h, _) = keywords_panel_at([1400.0, 2400.0]);
    let from = center(&h, "keywordCheck:mountains");
    press_and_move(&mut h, from, from + egui::vec2(0.0, 60.0));
    assert_eq!(h.app.ui.dragging_keyword, None);
    release(&mut h, from + egui::vec2(0.0, 60.0));
}

/// Keywords typed in the Keywords panel's box go inside the default parent too when they are
/// new (Lightroom Classic's Put New Keywords Inside This Keyword); keywords the library has, and
/// paths typed whole, stay as typed.
#[test]
fn typed_keywords_go_inside_the_default_parent() {
    let (mut h, ids) = keywords_panel();
    run(&mut h, "keyword.create", json!({"name": "Events"}));
    run(&mut h, "keyword.setDefaultParent", json!({"keyword": "Events"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "field:keyword"}));
    ask(&mut h, "ui.text", json!({"text": "Birthdays, mountains, Places|Lisbon"}));
    ask(&mut h, "ui.key", json!({"key": "Enter"}));
    let k = keywords_of(&h, ids[0]);
    for want in ["Events|Birthdays", "mountains", "Places|Lisbon"] {
        assert!(k.contains(&want.to_string()), "{want}: {k:?}");
    }
}

/// Dropping photos on a keyword says how many got it: one that had it already isn't counted.
#[test]
fn dropping_photos_counts_those_that_get_the_keyword() {
    let (mut h, ids) = keywords_panel_at([1400.0, 2400.0]);
    run(&mut h, "keyword.create", json!({"name": "Portugal"}));
    run(&mut h, "photo.setMeta", json!({"ids": [ids[1]], "addKeywords": ["Portugal"]}));
    drag(&mut h, &format!("thumb:{}", ids[0]), "keywordRow:Portugal");
    let toast = h.app.ui.toast.clone().map(|t| t.0).unwrap_or_default();
    assert!(toast.contains("1 photo") && !toast.contains("2 photos"), "{toast}");
}

/// Scrolled down a long list, ticking and unticking keywords leaves the tree where it is: the
/// Keywording box above grows and shrinks out of sight instead of pushing the rows down.
#[test]
fn ticking_a_keyword_keeps_the_list_in_place() {
    let (mut h, ids) = keywords_panel_at([1400.0, 760.0]);
    run(&mut h, "photo.setMeta", json!({"ids": ids, "keywords": []}));
    for i in 0..40 {
        run(&mut h, "keyword.create", json!({"name": format!("zz{i:02}")}));
    }
    scroll_row_to(&mut h, "keywordRow:zz30", 300.0);
    assert!(rect(&h, "field:keyword").top() < 0.0, "the box is scrolled out of sight");
    let mut box_moved = false;
    let picked: Vec<String> = (30..36).map(|i| format!("zz{i}")).collect();
    for (n, k) in picked.iter().chain(picked.iter().rev()).enumerate() {
        let (before, box_top) = (rect(&h, &format!("keywordRow:{k}")), rect(&h, "field:keyword").top());
        ask(&mut h, "ui.clickWidget", json!({"id": format!("keywordCheck:{k}")}));
        assert_eq!(rect(&h, &format!("keywordRow:{k}")), before, "{k} stayed under the pointer");
        // (the click found the row where it is drawn, not where a discarded pass had it)
        assert_eq!(keywords_of(&h, ids[0]).contains(k), n < picked.len(), "{k} was the one ticked: {:?}", keywords_of(&h, ids[0]));
        box_moved |= rect(&h, "field:keyword").top() != box_top;
    }
    assert!(keywords_of(&h, ids[0]).is_empty(), "ticked and unticked again");
    assert!(box_moved, "the box changed height (the list was held, not left alone)");
}

/// At the top of the panel the box is in sight: adding keyword chips pushes the list down
/// without scrolling the panel. Checkbox interaction is covered separately above.
#[test]
fn at_the_top_the_box_grows_in_sight() {
    let (mut h, ids) = keywords_panel_at([1400.0, 760.0]);
    run(&mut h, "photo.setMeta", json!({"ids": ids, "keywords": []}));
    let (title, box_top) = (rect(&h, "keywordList:topLevel"), rect(&h, "field:keyword"));
    for k in ["aaa1", "aaa2", "aaa3", "aaa4", "aaa5", "aaa6"] {
        run(&mut h, "keyword.create", json!({"name": k}));
        // Growing chips eventually push later rows outside this short viewport. Add through
        // the command so this layout regression never relies on clicking a clipped checkbox.
        run(&mut h, "photo.setMeta", json!({"ids": ids, "addKeywords": [k]}));
        assert!(ids.iter().all(|id| keywords_of(&h, *id).iter().any(|keyword| keyword == k)), "{k} was added to both photos");
    }
    assert_eq!(rect(&h, "field:keyword"), box_top, "the panel stays at its top");
    assert!(rect(&h, "keywordList:topLevel").top() > title.top(), "the chips pushed the list down");
}

/// Ticks clicked one right after another land on the rows clicked: a click looks a row up where
/// it was last drawn, not where a pass drawn again (the list held in place) first had it.
#[test]
fn ticks_in_quick_succession_land_on_their_rows() {
    let (mut h, ids) = keywords_panel_at([1400.0, 760.0]);
    run(&mut h, "photo.setMeta", json!({"ids": ids, "keywords": []}));
    for i in 0..40 {
        run(&mut h, "keyword.create", json!({"name": format!("zz{i:02}")}));
    }
    scroll_row_to(&mut h, "keywordRow:zz30", 300.0);
    let picked: Vec<String> = (30..36).map(|i| format!("zz{i}")).collect();
    for k in &picked {
        // (no settling in between, as a script or a quick hand clicks)
        let r = h.request("ui.clickWidget", json!({"id": format!("keywordCheck:{k}")}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    h.settle(SETTLE);
    let mut have = keywords_of(&h, ids[0]);
    have.sort();
    assert_eq!(have, picked);
}

/// Scroll the panel holding the Keyword List until the row `id` is at `y`. Rows out of sight
/// are not built (issue #4353), so the panel is scrolled toward the row until it is: down when it
/// comes after the rows built, up when it comes before them.
pub(crate) fn scroll_row_to(h: &mut Headless, id: &str, y: f32) {
    let path = id.strip_prefix("keywordRow:").unwrap_or(id).to_string();
    let place = listed(h).iter().position(|p| *p == path).unwrap_or_else(|| panic!("{path} is not in the list"));
    ask(h, "ui.hoverWidget", json!({"id": "keywordList:topLevel"}));
    for _ in 0..50 {
        if let Some(r) = h.app.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| *r) {
            ask(h, "ui.scroll", json!({"dx": 0, "dy": -(r.top() - y)}));
            return;
        }
        let listed = listed(h);
        let built = keyword_rows(h).first().and_then(|first| listed.iter().position(|p| p == first)).unwrap_or(0);
        ask(h, "ui.scroll", json!({"dx": 0, "dy": if place < built { 200 } else { -200 }}));
    }
    panic!("no {id} after scrolling");
}

/// The keywords the Keyword List lists, in order, built or not: what a test that a row is not
/// shown checks, since a row out of view is not built either.
pub(crate) fn listed(h: &mut Headless) -> Vec<String> {
    let filter: String = h.view.ctx.data(|d| d.get_temp(egui::Id::unique("keyword-list-filter"))).unwrap_or_default();
    let open = h.app.ui.keyword_list_open.clone();
    let (flat, rows) = h.app.caches.keyword_rows(&h.app.session.catalog, &filter, &open);
    rows.iter().filter_map(|&s| flat.row(s)).map(|r| r.path.to_string()).collect()
}

/// The keyword rows built this frame.
fn keyword_rows(h: &Headless) -> Vec<String> {
    h.app.widgets.iter().filter_map(|(w, _)| w.strip_prefix("keywordRow:")).map(str::to_string).collect()
}

/// A library with `keywords` top-level keywords (six to a photo), its Keyword List open.
fn many_keywords(keywords: u64) -> Headless {
    let mut s = lightcraft_engine::Session::new();
    for i in 0..keywords / 6 {
        let path = format!("/lightcraft-kw-test/IMG_{i:05}.jpg");
        let id = lightcraft_catalog::PhotoId(i + 1);
        let name = format!("IMG_{i:05}.jpg");
        let mut p = lightcraft_catalog::Photo::new(id, lightcraft_catalog::Source::File { path }, &name, "JPEG", 60, 40, "2026-01-01T00:00:00");
        p.meta.keywords = (0..6).map(|k| format!("Keyword {:05}", i * 6 + k)).collect();
        s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let mut h = Headless::new(LightcraftApp::new(s, Services { png: None, ..Default::default() }), [1400.0, 900.0], 1.0);
    ask(&mut h, "ui.set", json!({"view": "photoGrid", "right": "keywords"}));
    h
}

/// Given a library with 3,000 keywords, when the Keyword List is open, then a frame builds only
/// the few dozen rows near the screen (not all 3,000), and scrolling to the end reaches the last
/// keyword: the rows out of sight keep their room (issue #4353).
#[test]
fn the_keyword_list_builds_only_the_rows_near_the_screen() {
    const KEYWORDS: u64 = 3000;
    let mut h = many_keywords(KEYWORDS);
    let rows = keyword_rows(&h);
    assert!(!rows.is_empty() && rows.len() < 100, "{} of {KEYWORDS} keyword rows built", rows.len());
    assert!(rows.contains(&"Keyword 00000".to_string()), "{rows:?}");
    // all the way down
    ask(&mut h, "ui.hoverWidget", json!({"id": "keywordList:topLevel"}));
    ask(&mut h, "ui.scroll", json!({"dx": 0, "dy": -(KEYWORDS as f32) * 40.0}));
    for _ in 0..60 {
        h.step();
    }
    let rows = keyword_rows(&h);
    assert!(!rows.is_empty() && rows.len() < 100, "{} of {KEYWORDS} keyword rows built", rows.len());
    assert!(rows.contains(&format!("Keyword {:05}", KEYWORDS - 1)), "the last keyword is reached: {rows:?}");
    assert!(!rows.contains(&"Keyword 00000".to_string()), "{rows:?}");
}

/// Given a keyword's menu open in a long list, when the list scrolls until its row is far out of
/// view, then the menu stays open and still acts on that keyword: a row is known by its keyword, not
/// by where it falls among the rows built, and a row with its menu open is built out of view too.
#[test]
fn a_keywords_menu_stays_with_it_while_the_list_scrolls() {
    let mut h = many_keywords(3000);
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordRow:Keyword 00010", "button": "right"}));
    assert!(has(&h, "keywordMenu:defaultParent"), "the menu is open");
    ask(&mut h, "ui.hoverWidget", json!({"id": "keywordRow:Keyword 00004"}));
    ask(&mut h, "ui.scroll", json!({"dx": 0, "dy": -4000}));
    assert!(!keyword_rows(&h).contains(&"Keyword 00000".to_string()), "the list scrolled: {:?}", keyword_rows(&h));
    let hit = h.app.widget_hits.iter().rev().find(|(w, _)| w == "keywordRow:Keyword 00010").map(|(_, hit)| hit.interact_rect);
    assert!(hit.is_some_and(|r| !r.is_positive()), "the row is out of view: {hit:?}");
    assert!(has(&h, "keywordMenu:defaultParent"), "the menu is still open");
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordMenu:defaultParent"}));
    assert_eq!(h.app.session.catalog.default_keyword_parent().as_deref(), Some("Keyword 00010"));
}

/// Given a library with 3,000 keywords, when the Keyword List shows the first few dozen, then each
/// row tells screen readers its place in the whole list and the list's length, so the rows out of
/// view and not built are still known to be there.
#[test]
fn each_row_tells_screen_readers_its_place_in_the_whole_list() {
    const KEYWORDS: usize = 3000;
    let mut h = many_keywords(KEYWORDS as u64);
    h.view.ctx.enable_accesskit();
    for _ in 0..4 {
        h.step();
    }
    let tree = h.view.accesskit.as_ref().expect("AccessKit is on");
    let place = |name: &str| {
        let (id, node) = tree.nodes.iter().find(|(_, n)| n.role() == egui::accesskit::Role::ListItem && n.label() == Some(name))?;
        // AccessKit now carries the set size on the closest relevant container,
        // where the platform screen readers resolve it, rather than duplicating it on every row.
        let mut at = *id;
        let mut size = node.size_of_set();
        for _ in 0..tree.nodes.len() {
            if size.is_some() {
                break;
            }
            let Some((parent, container)) = tree.nodes.iter().find(|(_, n)| n.children().contains(&at)) else {
                break;
            };
            at = *parent;
            if container.role() != egui::accesskit::Role::GenericContainer {
                size = container.size_of_set();
            }
        }
        Some((node.position_in_set(), size))
    };
    assert!(keyword_rows(&h).len() < KEYWORDS / 10, "only the rows near the view are built");
    let (first, second) = (place("Keyword 00000"), place("Keyword 00001"));
    assert_eq!(first.and_then(|p| p.1), Some(KEYWORDS), "the list's length: {first:?}");
    assert_eq!(second.and_then(|p| p.1), Some(KEYWORDS));
    let (a, b) = (first.and_then(|p| p.0), second.and_then(|p| p.0));
    assert!(a.zip(b).is_some_and(|(a, b)| b == a + 1), "rows in order: {a:?} then {b:?}");
}

/// Given 3,000 keywords, when a script reveals a row far below the view, then the row is built and
/// in view, and a click on it picks the keyword: only the rows near the view are built, so a far
/// row is revealed before it is clicked.
#[test]
fn a_script_reveals_a_far_row_then_clicks_it() {
    let mut h = many_keywords(3000);
    assert!(!has(&h, "keywordRow:Keyword 02500"), "the row starts out of view, not built");
    ask(&mut h, "ui.revealWidget", json!({"id": "keywordRow:Keyword 02500"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "keywordRow:Keyword 02500"}));
    assert_eq!(h.app.ui.keyword_list_selected.as_deref(), Some("Keyword 02500"));
}

/// Revealing a keyword inside a closed level opens the levels above it. A widget that is not a
/// Keyword List row, a keyword the library doesn't have, one the filter leaves out, and any row
/// while the list isn't shown are refused, saying why.
#[test]
fn revealing_a_keyword_opens_its_level_and_refuses_what_it_cannot_show() {
    let (mut h, _) = keywords_panel();
    run(&mut h, "keyword.create", json!({"name": "Weddings", "parent": "Events"}));
    assert!(!listed(&mut h).contains(&"Events|Weddings".to_string()), "inside a closed level");
    ask(&mut h, "ui.revealWidget", json!({"id": "keywordShow:Events|Weddings"}));
    assert!(has(&h, "keywordShow:Events|Weddings"), "Events is open");
    let refused = |h: &mut Headless, id: &str| {
        let r = h.request("ui.revealWidget", json!({"id": id}), T);
        assert_eq!(r["ok"], false, "{id}: {r}");
        r["error"].as_str().unwrap_or_default().to_string()
    };
    assert!(refused(&mut h, "keywordList:create").contains("not a Keyword List row"));
    assert!(refused(&mut h, "keywordRow:Lisbon").contains("no keyword"));
    ask(&mut h, "ui.clickWidget", json!({"id": "field:keywordFilter"}));
    ask(&mut h, "ui.text", json!({"text": "mountain"}));
    assert!(refused(&mut h, "keywordRow:Events|Weddings").contains("filter"));
    ask(&mut h, "ui.revealWidget", json!({"id": "keywordRow:mountains"}));
    ask(&mut h, "ui.set", json!({"right": "info"}));
    assert!(refused(&mut h, "keywordRow:mountains").contains("isn't shown"));
}
