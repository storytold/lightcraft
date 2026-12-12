//! Caller-level probes run unchanged on native baseline and proposed SDK caller.
//! All input uses the real control channel; focus is never assigned by the test.
use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);
const FILTER: &str = "field:keywordFilter";

#[track_caller]
fn ask(h: &mut Headless, method: &str, params: Value) {
    let answer = h.request(method, params.clone(), T);
    assert_eq!(answer["ok"], true, "{method} {params}: {answer}");
    h.settled(SETTLE, &format!("after {method}"));
}

fn click(h: &mut Headless, widget: &str) {
    ask(h, "ui.clickWidget", json!({"id": widget}));
}

fn key(h: &mut Headless, name: &str, shift: bool) {
    ask(h, "ui.key", json!({"key": name, "shift": shift}));
}

fn text(h: &mut Headless, value: &str) {
    ask(h, "ui.text", json!({"text": value}));
}

fn focused(h: &Headless, widget: &str) -> bool {
    crate::text_field::focused(&h.view.ctx, widget)
        || craft::ui::runtime::focus::focused_rec(&h.view.ctx)
            .is_some_and(|rec| h.app.widget_hits.iter().any(|(name, hit)| name == widget && hit.id == rec.stop.id))
}

/// Resolve the actual clickable row/button Response, not its automation hover alias.
fn action_focused(h: &Headless, widget: &str) -> bool {
    let Some((_, rect)) = h.app.widgets.iter().find(|(name, _)| name == widget) else { return false };
    // the framework's focus record names the stop (egui's focus sits on the stop's arena root, the dock body, for a
    // member of an arena): the widget's registered response owns it; egui's own focus is the fallback for a stop that
    // is its own root
    if let Some(stop) = craft::ui::runtime::focus::focused_rec(&h.view.ctx).map(|rec| rec.stop.id) {
        return h.app.widget_hits.iter().any(|(name, hit)| name == widget && hit.id == stop)
            && h.view.ctx.read_response(stop).is_none_or(|response| response.rect == *rect && response.sense.senses_click());
    }
    h.view
        .ctx
        .memory(|memory| memory.focused())
        .and_then(|id| h.view.ctx.read_response(id))
        .is_some_and(|response| response.rect == *rect && response.sense.senses_click())
}

fn keywords() -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    ask(&mut h, "ui.set", json!({"view": "photoGrid", "right": "keywords"}));
    for name in ["Seam boundary A", "Seam boundary Z"] {
        ask(&mut h, "engine.execute", json!({"command": "keyword.create", "params": {"name": name}}));
    }
    ask(&mut h, "engine.execute", json!({"command": "library.select", "params": {"ids": []}}));
    click(&mut h, FILTER);
    text(&mut h, "Seam boundary");
    h
}

fn filter(h: &Headless) -> String {
    h.view.ctx.data(|data| data.get_temp(egui::Id::unique("keyword-list-filter"))).unwrap_or_default()
}

#[test]
fn actual_first_row_follows_header_and_enter_selects_that_row() {
    let mut h = keywords();
    // Enable Delete without assigning keyboard focus or manufacturing a stop.
    click(&mut h, "keywordRow:Seam boundary Z");
    click(&mut h, FILTER);
    let undo = h.app.session.undo.len();
    key(&mut h, "Tab", false);
    assert!(action_focused(&h, "keywordList:create"), "filter -> actual Create");
    key(&mut h, "Tab", false);
    assert!(action_focused(&h, "keywordList:delete"), "Create -> actual enabled Delete");
    key(&mut h, "Tab", false);
    assert!(action_focused(&h, "keywordRow:Seam boundary A"), "Delete -> actual FIRST row, not another SDK control");
    key(&mut h, "Enter", false);
    assert_eq!(h.app.ui.keyword_list_selected.as_deref(), Some("Seam boundary A"), "Enter activates the focused first row");
    assert_eq!(h.app.session.undo.len(), undo);
}

#[test]
fn first_row_shift_tab_returns_to_actual_delete_then_create_then_filter() {
    let mut h = keywords();
    // Native row clicks select a keyword but do not themselves take keyboard focus.
    // Reach the actual first row by the same real Tab path the native baseline passed.
    click(&mut h, "keywordRow:Seam boundary A");
    click(&mut h, FILTER);
    for _ in 0..3 {
        key(&mut h, "Tab", false);
    }
    assert!(action_focused(&h, "keywordRow:Seam boundary A"), "Tab gives the real FIRST row focus");
    key(&mut h, "Tab", true);
    assert!(action_focused(&h, "keywordList:delete"), "FIRST row -> actual Delete");
    key(&mut h, "Tab", true);
    assert!(action_focused(&h, "keywordList:create"));
    key(&mut h, "Tab", true);
    assert!(focused(&h, FILTER));
}

#[test]
fn actual_last_row_transitions_to_its_arrow_and_back_and_enter_selects_it() {
    let mut h = keywords();
    click(&mut h, "keywordRow:Seam boundary A");
    click(&mut h, FILTER);
    for _ in 0..3 {
        key(&mut h, "Tab", false);
    }
    assert!(action_focused(&h, "keywordRow:Seam boundary A"), "Tab starts on the actual FIRST row");
    // The two filtered leaf rows have no triangle; their checkboxes are disabled with no
    // selected photos. Each row's real Show Photos arrow remains its next focus stop.
    key(&mut h, "Tab", false);
    assert!(action_focused(&h, "keywordShow:Seam boundary A"));
    key(&mut h, "Tab", false);
    assert!(action_focused(&h, "keywordRow:Seam boundary Z"), "previous row's arrow -> actual LAST row");
    key(&mut h, "Tab", false);
    assert!(action_focused(&h, "keywordShow:Seam boundary Z"), "LAST row -> its actual action");
    key(&mut h, "Tab", true);
    assert!(action_focused(&h, "keywordRow:Seam boundary Z"), "last action -> actual LAST row");
    let undo = h.app.session.undo.len();
    key(&mut h, "Enter", false);
    assert_eq!(h.app.ui.keyword_list_selected.as_deref(), Some("Seam boundary Z"));
    assert_eq!(h.app.session.undo.len(), undo);
}

#[test]
fn create_and_delete_keep_real_actions_and_chosen_parent() {
    let mut h = keywords();
    click(&mut h, "keywordRow:Seam boundary Z");
    let undo = h.app.session.undo.len();
    click(&mut h, FILTER);
    key(&mut h, "Tab", false);
    key(&mut h, "Enter", false);
    assert!(matches!(&h.app.ui.dialog, Some(Dialog::KeywordTag { parent: Some(parent), .. }) if parent == "Seam boundary Z"));
    assert_eq!(h.app.session.undo.len(), undo, "opening a dialog is no document edit");
}

#[test]
fn caret_selection_return_and_escape_keep_filter_out_of_document_history() {
    let mut h = keywords();
    let undo = h.app.session.undo.len();
    key(&mut h, "End", false);
    key(&mut h, "Left", true);
    text(&mut h, "X");
    assert_eq!(filter(&h), "Seam boundarX", "typing replaces just the selected character");
    key(&mut h, "Enter", false);
    assert_eq!(filter(&h), "Seam boundarX");
    assert!(!focused(&h, FILTER), "single-line Return ends the edit");
    click(&mut h, FILTER);
    key(&mut h, "End", false);
    text(&mut h, " unfinished");
    key(&mut h, "Escape", false);
    assert_eq!(filter(&h), "Seam boundarX", "Escape restores the value at the start of this edit");
    assert_eq!(h.app.session.undo.len(), undo);
}

#[test]
fn hidden_panel_keeps_filter_but_reopening_starts_a_fresh_edit() {
    let mut h = keywords();
    let undo = h.app.session.undo.len();
    h.app.ui.toggle_folded("keywordList");
    h.settled(SETTLE, "after toggling keywordList");
    h.app.ui.toggle_folded("keywordList");
    h.settled(SETTLE, "after toggling keywordList");
    assert_eq!(filter(&h), "Seam boundary");
    click(&mut h, FILTER);
    key(&mut h, "End", false);
    text(&mut h, " unfinished");
    key(&mut h, "Escape", false);
    assert_eq!(filter(&h), "Seam boundary", "hidden edit cannot restore a stale empty value");
    assert_eq!(h.app.session.undo.len(), undo);
}

/// The widget whose control has keyboard focus.
fn focused_widget(h: &Headless) -> Option<String> {
    let stop = craft::ui::runtime::focus::focused_rec(&h.view.ctx)?.stop.id;
    h.app.widget_hits.iter().rev().find(|(_, hit)| hit.id == stop).map(|(name, _)| name.clone())
}

/// Sixty keywords, filtered down to them, in a window that shows about twenty rows.
fn long_list() -> Headless {
    let mut session = lightcraft_engine::Session::with_demo();
    for n in 0..60 {
        session.execute("keyword.create", &json!({"name": format!("Seam long {n:02}")})).expect("fixture keyword");
    }
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 760.0], 1.0);
    ask(&mut h, "ui.set", json!({"view": "photoGrid", "right": "keywords"}));
    ask(&mut h, "engine.execute", json!({"command": "library.select", "params": {"ids": []}}));
    click(&mut h, FILTER);
    text(&mut h, "Seam long");
    h
}

/// Given a list longer than the view, when Tab goes from row to row, then it reaches the last row
/// before it leaves the list: a row Tab reaches is scrolled into view, so the one after it is built
/// (rows out of view are not, issue #4353).
#[test]
fn tab_reaches_every_row_of_a_list_longer_than_the_view() {
    let mut h = long_list();
    assert!(!h.app.widgets.iter().any(|(name, _)| name == "keywordRow:Seam long 59"), "the last row starts out of view, not built");
    click(&mut h, FILTER);
    let mut reached = Vec::new();
    for _ in 0..130 {
        key(&mut h, "Tab", false);
        let widget = focused_widget(&h).unwrap_or_default();
        if let Some(row) = widget.strip_prefix("keywordRow:") {
            reached.push(row.to_string());
        } else if !reached.is_empty() && !widget.starts_with("keywordShow:") {
            break; // out of the list
        }
    }
    let expected: Vec<String> = (0..60).map(|n| format!("Seam long {n:02}")).collect();
    assert_eq!(reached, expected, "Tab stops on every row in order");
}

/// Given a row with keyboard focus, when the list is scrolled until the row is far out of view and
/// then back, then the row keeps the focus all along, and Tab goes on from it to its arrow.
#[test]
fn a_focused_row_keeps_focus_while_scrolled_away_and_back() {
    let mut h = long_list();
    click(&mut h, FILTER);
    // (Create, then the first row: Delete is off with no keyword picked)
    for _ in 0..2 {
        key(&mut h, "Tab", false);
    }
    assert_eq!(focused_widget(&h).as_deref(), Some("keywordRow:Seam long 00"));
    ask(&mut h, "ui.hoverWidget", json!({"id": "keywordRow:Seam long 05"}));
    ask(&mut h, "ui.scroll", json!({"dx": 0, "dy": -1200}));
    let hit = h.app.widget_hits.iter().rev().find(|(name, _)| name == "keywordRow:Seam long 00").map(|(_, hit)| hit.interact_rect);
    assert!(hit.is_some_and(|r| !r.is_positive()), "the row is out of view: {hit:?}");
    assert_eq!(focused_widget(&h).as_deref(), Some("keywordRow:Seam long 00"), "focus stays while it is out of view");
    ask(&mut h, "ui.scroll", json!({"dx": 0, "dy": 2400}));
    assert_eq!(focused_widget(&h).as_deref(), Some("keywordRow:Seam long 00"), "and once it is back");
    key(&mut h, "Tab", false);
    assert_eq!(focused_widget(&h).as_deref(), Some("keywordShow:Seam long 00"));
}

/// Given a focused row scrolled out of view, when Tab moves the focus on to the row's arrow, then the
/// arrow has it and is scrolled into view: the row stays built while focus passes between its controls.
#[test]
fn tab_from_a_row_scrolled_away_moves_to_its_arrow() {
    let mut h = long_list();
    click(&mut h, FILTER);
    // (Create, then the first row: Delete is off with no keyword picked)
    for _ in 0..2 {
        key(&mut h, "Tab", false);
    }
    assert_eq!(focused_widget(&h).as_deref(), Some("keywordRow:Seam long 00"));
    ask(&mut h, "ui.hoverWidget", json!({"id": "keywordRow:Seam long 05"}));
    ask(&mut h, "ui.scroll", json!({"dx": 0, "dy": -1200}));
    // (the wheel glides over a few frames)
    for _ in 0..60 {
        h.step();
    }
    let hit = |h: &Headless| h.app.widget_hits.iter().rev().find(|(name, _)| name == "keywordShow:Seam long 00").map(|(_, hit)| hit.interact_rect);
    assert!(hit(&h).is_some_and(|r| !r.is_positive()), "the row is out of view: {:?}", hit(&h));
    key(&mut h, "Tab", false);
    assert_eq!(focused_widget(&h).as_deref(), Some("keywordShow:Seam long 00"));
    // (the scroll glides over a few frames)
    for _ in 0..60 {
        h.step();
    }
    assert_eq!(focused_widget(&h).as_deref(), Some("keywordShow:Seam long 00"), "and keeps it");
    assert!(hit(&h).is_some_and(|r| r.is_positive()), "the arrow is scrolled into view: {:?}", hit(&h));
}
