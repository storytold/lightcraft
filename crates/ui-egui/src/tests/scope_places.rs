//! Moving a scope out of the histogram to a dock panel and back (`view.scopePlace`): where the panel sits, what is
//! measured there, how closing, hiding, resetting, saving and a locked workspace treat it, and that it works from
//! the keyboard.

use std::time::Duration;

use craft::behavior::dock::{Action, DockEdge, DockPlacement, Location, Target};
use serde_json::{Value, json};

use crate::docking::Panel;
use crate::headless::Headless;
use crate::state::{Scope, UiState};
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// The demo library in Detail with the Edit panel on a selected photo.
fn edit_panel() -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    let id = h.app.session.visible_cloned()[0].0;
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.set", json!({"view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    settled(&mut h);
    h
}

fn settled(h: &mut Headless) {
    h.settle(SETTLE);
    for _ in 0..3 {
        h.step();
    }
    h.settle(SETTLE);
}

fn run(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    settled(h);
    r
}

fn done(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = run(h, command, params);
    assert_eq!(r["ok"], true, "{command}: {r}");
    r["result"].clone()
}

fn place(h: &mut Headless, scope: &str, place: &str) -> Value {
    done(h, "view.scopePlace", json!({"scope": scope, "place": place}))
}

fn widget(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| *r)
}

fn rect(h: &Headless, id: &str) -> egui::Rect {
    widget(h, id).unwrap_or_else(|| panic!("no widget {id} on screen"))
}

fn docked(h: &Headless, panel: Panel) -> bool {
    h.app.ui.docking.as_ref().is_some_and(|workspace| workspace.layout().contains(&panel))
}

fn has_tabs(h: &Headless) -> bool {
    widget(h, "scopeTab:vectorscope").is_some() || widget(h, "scopeTab:waveform").is_some()
}

/// An edit makes a newer frame, and `scope`'s plot is of it.
fn measures_an_edit(h: &mut Headless, scope: Scope, value: i32) {
    let before = h.app.renderer.scope_frame.as_ref().map(|f| f.key);
    done(h, "develop.set", json!({"control": "color.saturation", "value": value}));
    let frame = h.app.renderer.scope_frame.as_ref().map(|f| f.key);
    assert_ne!(frame, before, "a newer frame");
    assert_eq!(h.app.renderer.scope_measurement(scope).map(|m| m.key), frame, "{scope:?} is measured on the newest frame");
}

#[test]
fn a_scope_leaves_the_histogram_for_a_dock_panel_and_comes_back() {
    let mut h = edit_panel();
    done(&mut h, "view.vectorscope", json!({"show": true}));
    done(&mut h, "view.waveform", json!({"show": true}));
    assert!(has_tabs(&h) && !docked(&h, Panel::Vectorscope) && !docked(&h, Panel::Waveform), "under the histogram until moved");
    let r = place(&mut h, "waveform", "column");
    assert_eq!((&r["place"], &r["on"], &r["front"]), (&json!("column"), &json!(true), &json!(true)), "{r}");
    assert!(docked(&h, Panel::Waveform) && !has_tabs(&h), "one scope left under the histogram: no tabs");
    let panel = rect(&h, "panel:waveform");
    assert!(panel.contains_rect(rect(&h, "waveform")), "drawn in its panel");
    assert!(!panel.intersects(rect(&h, "vectorscope")), "the other stays under the histogram");
    let r = place(&mut h, "waveform", "histogram");
    assert_eq!(r["place"], "histogram", "{r}");
    assert!(!docked(&h, Panel::Waveform) && has_tabs(&h));
    assert_eq!(h.app.ui.scopes.front(), Some(Scope::Waveform), "back in front");
}

#[test]
fn each_place_is_where_it_says_and_both_scopes_are_measured_there() {
    for to in ["column", "below", "floating"] {
        let mut h = edit_panel();
        assert_eq!(place(&mut h, "vectorscope", to)["place"], to);
        assert_eq!(place(&mut h, "waveform", to)["place"], to);
        let canvas = h.app.canvas_rect.expect("the photo");
        let (v, w) = (rect(&h, "panel:vectorscope"), rect(&h, "panel:waveform"));
        match to {
            "column" => {
                assert!(v.left() >= canvas.right() && w.left() >= canvas.right(), "beside the photo: {v:?} {w:?} {canvas:?}");
                assert!(w.top() >= v.bottom(), "the second goes under the first: {v:?} {w:?}");
            }
            "below" => {
                let view = rect(&h, "panel:photoView");
                let strip = rect(&h, "filmstrip");
                assert!(strip.is_positive() && view.contains_rect(strip) && strip.top() >= canvas.bottom());
                let view_bottom = view.bottom();
                assert!(v.top() >= view_bottom && w.top() >= view_bottom, "below the photo and filmstrip: {v:?} {w:?}, bottom {view_bottom}");
                assert!(w.left() >= v.right(), "the second goes beside the first: {v:?} {w:?}");
            }
            _ => {
                assert!(v.intersects(canvas) && w.intersects(canvas), "over the photo: {v:?} {w:?} {canvas:?}");
                assert_ne!(v.min, w.min, "both default floats have distinct positions: {v:?} {w:?}");
            }
        }
        measures_an_edit(&mut h, Scope::Vectorscope, 40);
        measures_an_edit(&mut h, Scope::Waveform, -40);
    }
}

#[test]
fn an_explicit_float_rect_can_coincide_with_another_scope() {
    let mut h = edit_panel();
    place(&mut h, "vectorscope", "floating");
    let floating_rect = |h: &Headless, panel: Panel| {
        let workspace = h.app.ui.docking.as_ref().expect("a workspace");
        workspace.layout().floating.iter().find(|window| window.contains(&panel)).expect("a floating scope").rect
    };
    let r = floating_rect(&h, Panel::Vectorscope);
    done(&mut h, "view.scopePlace", json!({"scope": "waveform", "place": "floating", "rect": [r.left(), r.top(), r.width(), r.height()]}));
    assert_eq!(floating_rect(&h, Panel::Waveform), r, "honors the explicit rect");
}

#[test]
fn a_closed_scope_keeps_its_place_when_its_anchor_moves() {
    for (original, destination) in [("below", "histogram"), ("column", "floating")] {
        let mut h = edit_panel();
        place(&mut h, "vectorscope", original);
        place(&mut h, "waveform", original);
        done(&mut h, "ui.dock", json!({"operation": "close", "panel": "waveform"}));
        assert_eq!(place(&mut h, "vectorscope", destination)["place"], destination);
        let hidden = done(&mut h, "view.waveform", json!({"show": false}));
        assert_eq!(hidden["place"], original, "the closed scope's recorded place");
        assert!(!docked(&h, Panel::Waveform), "moving its anchor leaves the scope closed");
        let reopened = done(&mut h, "view.waveform", json!({"show": true}));
        assert_eq!(reopened["place"], original, "the reopened scope's place");
        assert!(docked(&h, Panel::Waveform));
    }
}

#[test]
fn dock_commands_keep_a_hidden_scope_in_its_column_when_its_fellow_moves() {
    let rect = [200, 150, 340, 280];
    let float = json!({"operation": "float", "panel": "vectorscope", "rect": rect});
    let move_to_tools = json!({"operation": "move", "panel": "vectorscope", "target": "tools", "zone": "below"});
    let raw_float = Action::float(Panel::Vectorscope, egui::Rect::from_min_size(egui::pos2(200.0, 150.0), egui::vec2(340.0, 280.0)));
    let raw_move = Action::move_beside(Panel::Vectorscope, Panel::Tools, DockPlacement::group(true, None));
    let to_tools = || Target::at(Panel::Tools, DockPlacement::group(true, None));
    let raw_panel = Action::move_panel(Panel::Vectorscope, to_tools());
    let raw_group = Action::move_group(Panel::Vectorscope, to_tools());
    let raw_column = Action::move_column(Panel::Vectorscope, to_tools());
    let raw_restore = Action::restore(Panel::Vectorscope, Location::new(Some(Panel::Tools), DockPlacement::group(true, None)));
    for (params, destination, closed) in [
        (json!({"action": raw_panel}), "docked", false),
        (json!({"action": raw_restore}), "docked", false),
        (json!({"action": raw_group}), "docked", false),
        (json!({"action": raw_column}), "docked", false),
        (float.clone(), "floating", false),
        (float, "floating", true),
        (move_to_tools.clone(), "docked", false),
        (move_to_tools, "docked", true),
        (json!({"action": raw_float}), "floating", false),
        (json!({"action": raw_move}), "docked", false),
    ] {
        let mut h = edit_panel();
        place(&mut h, "vectorscope", "column");
        place(&mut h, "waveform", "column");
        if closed {
            done(&mut h, "ui.dock", json!({"operation": "close", "panel": "vectorscope"}));
        }
        done(&mut h, "ui.dock", json!({"operation": "close", "panel": "waveform"}));
        done(&mut h, "ui.dock", params.clone());
        assert!(!docked(&h, Panel::Waveform), "{params} reopened the waveform");
        assert_eq!(done(&mut h, "view.vectorscope", json!({"show": true}))["place"], destination, "{params}");
        assert_eq!(done(&mut h, "view.waveform", json!({"show": true}))["place"], "column", "{params}");
        assert!(docked(&h, Panel::Waveform));
    }
}

#[test]
fn a_bigger_panel_draws_a_bigger_plot() {
    for (scope, panel) in [("vectorscope", "vectorscope"), ("waveform", "waveform")] {
        let mut h = edit_panel();
        done(&mut h, "view.scopePlace", json!({"scope": scope, "place": "floating", "rect": [100, 100, 300, 260]}));
        let small = rect(&h, scope);
        done(&mut h, "ui.dock", json!({"operation": "moveFloating", "panel": panel, "rect": [100, 100, 600, 560]}));
        let big = rect(&h, scope);
        assert!(big.width() > small.width() && big.height() > small.height(), "{scope}: {small:?} {big:?}");
    }
}

#[test]
fn closing_turns_a_scope_off_and_it_reopens_where_it_was() {
    let mut h = edit_panel();
    place(&mut h, "waveform", "below");
    done(&mut h, "ui.dock", json!({"operation": "close", "panel": "waveform"}));
    assert!(!h.app.ui.scopes.is_on(Scope::Waveform) && !docked(&h, Panel::Waveform));
    let r = done(&mut h, "view.waveform", json!({}));
    assert_eq!((&r["show"], &r["place"], &r["front"]), (&json!(true), &json!("below"), &json!(true)), "{r}");
    assert!(docked(&h, Panel::Waveform));
    let r = done(&mut h, "view.waveform", json!({"show": false}));
    assert!(!docked(&h, Panel::Waveform), "{r}");
    done(&mut h, "view.waveform", json!({"show": true}));
    assert!(docked(&h, Panel::Waveform));
    // Hide All Panels takes the panel with the others and brings it back
    done(&mut h, "view.allPanels", json!({"hide": true}));
    assert!(!docked(&h, Panel::Waveform) && !h.app.ui.scopes.is_on(Scope::Waveform));
    done(&mut h, "view.allPanels", json!({"hide": false}));
    assert!(docked(&h, Panel::Waveform) && h.app.ui.scopes.is_on(Scope::Waveform));
    done(&mut h, "ui.dock.reset", json!({}));
    assert!(!docked(&h, Panel::Waveform) && h.app.ui.scopes.is_on(Scope::Waveform), "back under the histogram, still on");
    assert_eq!(done(&mut h, "view.waveform", json!({"show": true}))["place"], "histogram");
    // ui.dock opens a scope that isn't shown before floating it
    done(&mut h, "ui.dock", json!({"operation": "float", "panel": "vectorscope", "rect": [200, 200, 320, 280]}));
    assert!(docked(&h, Panel::Vectorscope) && h.app.ui.scopes.is_on(Scope::Vectorscope));
}

#[test]
fn places_survive_a_save_and_settings_without_them_load_as_before() {
    let mut h = edit_panel();
    done(&mut h, "view.scopePlace", json!({"scope": "vectorscope", "place": "floating", "rect": [200, 150, 340, 280]}));
    place(&mut h, "waveform", "column");
    let load = |ui: &UiState| serde_json::from_value::<UiState>(serde_json::to_value(ui).expect("serialize")).expect("deserialize").sanitized();
    let back = load(&h.app.ui);
    assert_eq!(back.docking, h.app.ui.docking, "places, sizes and the floating rect");
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
    app.ui = back;
    let mut again = Headless::new(app, [1400.0, 1000.0], 1.0);
    settled(&mut again);
    assert!(docked(&again, Panel::Vectorscope) && docked(&again, Panel::Waveform));
    assert_eq!(done(&mut again, "view.waveform", json!({"show": true}))["place"], "column");
    assert_eq!(done(&mut again, "view.vectorscope", json!({"show": true}))["place"], "floating");
    let mut plain = UiState::default();
    plain.scopes.show(Scope::Waveform);
    let plain = load(&plain);
    assert!(plain.scopes.is_on(Scope::Waveform) && !plain.docked_scope_shown(Scope::Waveform));
}

#[test]
fn a_locked_workspace_and_bad_params_change_nothing() {
    let mut h = edit_panel();
    done(&mut h, "view.vectorscope", json!({"show": true}));
    place(&mut h, "waveform", "column");
    for bad in [
        json!({}),
        json!({"scope": "parade", "place": "column"}),
        json!({"scope": "vectorscope", "place": "docked"}),
        json!({"scope": "vectorscope", "place": "floating", "rect": [0, 0, 0, 100]}),
        json!({"scope": "vectorscope", "place": "floating", "rect": "big"}),
        json!({"scope": "vectorscope", "place": "column", "rect": [0, 0, 100, 100]}),
    ] {
        let before = (h.app.ui.docking.clone(), h.app.ui.scopes.clone());
        let r = run(&mut h, "view.scopePlace", bad.clone());
        assert_eq!(r["ok"], false, "{bad}: {r}");
        assert_eq!((h.app.ui.docking.clone(), h.app.ui.scopes.clone()), before, "{bad}");
    }
    let r = h.request("ui.set", json!({"docking": {"locked": true}}), T);
    assert_eq!(r["ok"], true, "{r}");
    settled(&mut h);
    let before = (h.app.ui.docking.clone(), h.app.ui.scopes.clone());
    for (command, params) in [
        ("view.scopePlace", json!({"scope": "vectorscope", "place": "below"})),
        ("view.scopePlace", json!({"scope": "waveform", "place": "histogram"})),
        ("view.waveform", json!({"show": false})),
    ] {
        let r = run(&mut h, command, params.clone());
        assert_eq!(r["ok"], false, "{params}: {r}");
        assert_eq!((h.app.ui.docking.clone(), h.app.ui.scopes.clone()), before, "{params}");
    }
}

#[test]
fn a_docked_scope_measures_in_other_tools_and_with_tools_closed() {
    let mut h = edit_panel();
    place(&mut h, "waveform", "below");
    for (right, value) in [("crop", 30), ("none", -30)] {
        let r = h.request("ui.set", json!({"right": right}), T);
        assert_eq!(r["ok"], true, "{r}");
        settled(&mut h);
        measures_an_edit(&mut h, Scope::Waveform, value);
    }
    // the selected area's controls are in its panel then
    let r = done(&mut h, "view.waveform", json!({"show": true, "selectArea": true}));
    assert_eq!(r["selectArea"], true, "{r}");
    assert!(rect(&h, "panel:waveform").intersects(rect(&h, "button:scopeSelectArea")));
}

/// A key pressed through the automation interface.
fn key(h: &mut Headless, name: &str) {
    let r = h.request("ui.key", json!({"key": name, "shift": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..3 {
        h.step();
    }
}

fn focused(h: &Headless) -> Option<egui::Id> {
    craft::ui::runtime::focus::focused_rec(&h.view.ctx).map(|focus| focus.stop.id)
}

#[test]
fn the_settings_menu_moves_a_scope_from_the_keyboard_and_says_so() {
    let mut h = edit_panel();
    done(&mut h, "view.vectorscope", json!({"show": true}));
    let settings = h.app.widget_hits.iter().find(|(name, _)| name == "button:vectorscopeSettings").map(|(_, hit)| hit.id).expect("the button");
    for _ in 0..120 {
        if focused(&h) == Some(settings) {
            break;
        }
        key(&mut h, "Tab");
    }
    assert_eq!(focused(&h), Some(settings), "Tab reaches the settings button");
    key(&mut h, "Enter");
    // under the histogram the last row is Float
    key(&mut h, "End");
    key(&mut h, "Enter");
    settled(&mut h);
    let workspace = h.app.ui.docking.as_ref().expect("a workspace");
    assert!(workspace.layout().floating.iter().any(|window| window.contains(&Panel::Vectorscope)), "moved to a floating window");
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert_eq!(toast, "Vectorscope floating", "the move is announced");
    let panel = rect(&h, "panel:vectorscope");
    let focus = focused(&h).expect("the focus is not dropped");
    assert!(h.app.widget_hits.iter().any(|(_, hit)| hit.id == focus && panel.intersects(hit.interact_rect)), "the focus followed the scope");
}

#[test]
fn a_scope_sharing_a_column_with_tools_is_not_in_a_column_of_its_own() {
    let mut h = edit_panel();
    place(&mut h, "vectorscope", "column");
    place(&mut h, "waveform", "column");
    done(&mut h, "ui.dock", json!({"operation": "move", "panel": "waveform", "target": "tools", "zone": "below"}));
    assert_eq!(done(&mut h, "view.waveform", json!({"show": true}))["place"], "docked");
    // the other scope gets a column of its own, not one under its fellow beside Tools
    assert_eq!(place(&mut h, "vectorscope", "column")["place"], "column");
    let columns = crate::docking::columns(h.app.ui.docking.as_ref().expect("a workspace"), DockEdge::End);
    let holds = |groups: &[Vec<Panel>], panel: Panel| groups.iter().any(|group| group.contains(&panel));
    assert!(
        columns.iter().any(|(_, groups)| holds(groups, Panel::Vectorscope) && groups.iter().flatten().all(|panel| panel.scope().is_some())),
        "{columns:?}"
    );
    assert!(columns.iter().any(|(_, groups)| holds(groups, Panel::Waveform) && holds(groups, Panel::Tools)), "{columns:?}");
}

#[test]
fn a_narrow_window_measures_and_controls_only_the_scope_it_shows() {
    let mut h = edit_panel();
    done(&mut h, "view.vectorscope", json!({"show": true}));
    place(&mut h, "waveform", "column");
    let saved = h.app.ui.docking.clone();
    // too narrow for Tools, the scope's column and the photo at their least widths
    let r = h.request("ui.resize", json!({"width": 800.0, "height": 1000.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    settled(&mut h);
    let column = |h: &Headless, panel| crate::docking::column_rect(&h.view.ctx, panel);
    assert!(column(&h, Panel::Tools).is_some() && column(&h, Panel::Waveform).is_none(), "the columns are merged");
    assert!(widget(&h, "panel:right_panel").is_some() && widget(&h, "panel:waveform").is_none(), "Tools is in front");
    assert_eq!(h.app.ui.docking, saved, "the saved layout is not changed");
    assert!(!h.app.renderer.measure_scopes.contains(&Scope::Waveform), "a scope behind a tab is not measured");
    assert_eq!(done(&mut h, "view.waveform", json!({"show": true}))["front"], false);
    done(&mut h, "view.scopeFront", json!({"scope": "waveform"}));
    assert_eq!(done(&mut h, "view.waveform", json!({"show": true}))["front"], true);
    measures_an_edit(&mut h, Scope::Waveform, 30);
    done(&mut h, "view.waveform", json!({"show": true, "selectArea": true}));
    assert!(rect(&h, "panel:waveform").intersects(rect(&h, "button:scopeSelectArea")), "the controls are in the scope that shows");
}

#[test]
fn revealing_a_collapsed_scope_keeps_pending_panel_visibility() {
    let mut h = edit_panel();
    place(&mut h, "waveform", "column");
    done(&mut h, "ui.dock", json!({"action": craft::behavior::dock::Action::set_iconic(Panel::Waveform, true)}));
    assert!(!crate::docking::drawn_exposed(&h.app, Panel::Waveform));

    // Queue the two commands without a draw to sync the Library in between.
    let library = !h.app.ui.left_panel;
    h.app.run("view.leftPanel", json!({})).unwrap();
    h.app.run("view.scopeFront", json!({"scope": "waveform"})).unwrap();
    assert_eq!(docked(&h, Panel::Library), library);
    assert!(crate::docking::drawn_exposed(&h.app, Panel::Waveform));
}

#[test]
fn only_a_scope_expands_a_column_collapsed_to_icons() {
    let mut h = edit_panel();
    place(&mut h, "waveform", "column");
    for panel in [Panel::Tools, Panel::Waveform] {
        done(&mut h, "ui.dock", json!({"action": craft::behavior::dock::Action::set_iconic(panel, true)}));
        assert!(!crate::docking::exposed(&h.app, panel));
    }
    // a command on the tools, and the dock's own open and activate, leave the user's collapse as it is
    h.app.run("view.rightPanel", json!({})).unwrap();
    assert!(!crate::docking::exposed(&h.app, Panel::Tools));
    for operation in ["open", "activate"] {
        done(&mut h, "ui.dock", json!({"operation": operation, "panel": "tools"}));
        assert!(!crate::docking::exposed(&h.app, Panel::Tools), "{operation}");
    }
    // a scope asked for by name comes out
    done(&mut h, "view.scopeFront", json!({"scope": "waveform"}));
    assert!(crate::docking::exposed(&h.app, Panel::Waveform));
    assert!(!crate::docking::exposed(&h.app, Panel::Tools));
}

#[test]
fn opening_or_activating_a_scope_selects_its_tab_in_a_narrow_window() {
    let mut h = edit_panel();
    place(&mut h, "waveform", "column");
    let saved = h.app.ui.docking.clone();
    let r = h.request("ui.resize", json!({"width": 800.0, "height": 1000.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    settled(&mut h);
    let refusal = h.app.run("view.waveform", json!({"show": true, "selectArea": true})).unwrap_err();
    assert!(refusal.contains("view.scopeFront") && refusal.contains("not showing"), "{refusal}");
    // a setting alone leaves the other scope off, while the Waveform's panel is still behind a tab
    let refusal = h.app.run("view.vectorscope", json!({"selectArea": true, "zoom": 2})).unwrap_err();
    assert!(refusal.contains("view.scopeFront") && refusal.contains("not showing"), "{refusal}");

    for operation in ["open", "activate"] {
        done(&mut h, "ui.dock", json!({"operation": operation, "panel": "waveform"}));
        assert!(h.app.renderer.measure_scopes.contains(&Scope::Waveform));
        done(&mut h, "ui.dock", json!({"operation": "activate", "panel": "tools"}));
        assert!(!h.app.renderer.measure_scopes.contains(&Scope::Waveform));
    }
    assert_eq!(h.app.ui.docking, saved);
}

#[test]
fn an_open_flyout_measures_and_shows_controls_for_a_strip_or_docked_scope() {
    for panel in [Panel::Tools, Panel::Waveform] {
        let mut h = edit_panel();
        if panel == Panel::Tools {
            done(&mut h, "view.waveform", json!({"show": true}));
        } else {
            place(&mut h, "waveform", "column");
        }
        done(&mut h, "ui.dock", json!({"action": craft::behavior::dock::Action::set_iconic(panel, true)}));
        assert!(!h.app.renderer.measure_scopes.contains(&Scope::Waveform));
        h.app.dock_flyout = Some(panel);
        settled(&mut h);
        assert!(widget(&h, "button:scopeSelectArea").is_some());
        measures_an_edit(&mut h, Scope::Waveform, 30);
        let _ = h.app.headless_screenshot(&h.view.ctx, false);
        assert_eq!(h.app.dock_flyout, Some(panel));
        h.app.dock_flyout = None;
        settled(&mut h);
        assert!(!h.app.renderer.measure_scopes.contains(&Scope::Waveform));
    }
}
