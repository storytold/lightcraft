//! Headless tests of the point-curve editor: dragging points, resetting, presets.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};
use lightcraft_pipeline::{ParametricCurve, ParametricGraph};

const T: Duration = Duration::from_secs(20);

/// Detail view with the Edit panel's Curve flyout open on `channel`.
fn curve_open(channel: &str) -> Headless {
    curve_open_with(lightcraft_engine::Session::with_demo(), channel)
}

fn curve_open_with(session: lightcraft_engine::Session, channel: &str) -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(session, services);
    let mut h = Headless::new(app, [1200.0, 1400.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.right = crate::state::RightPanel::Edit;
    if !h.app.ui.section_open("light") {
        h.app.ui.toggle_section("light");
    }
    if !h.app.ui.flyout_open("curve") {
        h.app.ui.toggle_flyout("curve");
    }
    h.app.ui.curve_channel = channel.into();
    h.step();
    h.step();
    h
}

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) -> serde_json::Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    r["result"].clone()
}

/// The parametric graph the panel draws for the selected photo's settings (its process decides fitted or analytic).
fn graph(h: &Headless) -> ParametricGraph {
    ParametricGraph::new(&develop(h))
}

fn develop(h: &Headless) -> lightcraft_develop::DevelopSettings {
    let id = h.app.session.active().expect("active photo");
    (*h.app.session.develop_of(id).unwrap_or_default()).clone()
}

fn pts(v: &[lightcraft_geom::Point]) -> Vec<(f64, f64)> {
    v.iter().map(|p| (p.x, p.y)).collect()
}

/// Side of the (square) curve graph in screen points.
fn curve_side(h: &mut Headless) -> f64 {
    let r = h.request("ui.widgets", json!({"filter": "curve"}), T);
    let w = r["result"].as_array().unwrap().iter().find(|w| w["id"] == "curve").cloned().unwrap_or_else(|| panic!("curve widget on screen: {r}"));
    w["rect"][2].as_f64().unwrap()
}

#[test]
fn dragging_a_point_moves_it_in_both_axes_with_one_undo_step() {
    let mut h = curve_open("master");
    exec(&mut h, "develop.curve", json!({"channel": "master", "points": [[0.0, 0.0], [0.5, 0.5], [1.0, 1.0]]}));
    h.step();
    let side = curve_side(&mut h);
    let undo_before = h.app.session.undo.len();
    // grab the middle point and drag it up-left: x 0.5 → 0.4, y 0.5 → 0.7
    let r = h.request("ui.dragWidget", json!({"id": "curve", "fx": 0.5, "fy": 0.5, "dx": -0.1 * side, "dy": -0.2 * side, "steps": 12}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let c = pts(&develop(&h).curve.master);
    assert_eq!(c.len(), 3, "dragging moves the point, it doesn't add one: {c:?}");
    assert!((c[1].0 - 0.4).abs() < 0.03, "x follows the pointer: {c:?}");
    assert!((c[1].1 - 0.7).abs() < 0.03, "y follows the pointer: {c:?}");
    assert_eq!(h.app.session.undo.len(), undo_before + 1, "one undo step per drag");
}

#[test]
fn alt_dragging_a_point_moves_it_a_tenth_as_far() {
    let mut h = curve_open("master");
    exec(&mut h, "develop.curve", json!({"channel": "master", "points": [[0.0, 0.0], [0.5, 0.5], [1.0, 1.0]]}));
    h.step();
    let side = curve_side(&mut h);
    // the same drag as above with ⌥ held: x 0.5 → ~0.49, y 0.5 → ~0.52
    let r =
        h.request("ui.dragWidget", json!({"id": "curve", "fx": 0.5, "fy": 0.5, "dx": -0.1 * side, "dy": -0.2 * side, "steps": 12, "alt": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let c = pts(&develop(&h).curve.master);
    assert_eq!(c.len(), 3, "{c:?}");
    assert!(c[1].0 < 0.5 && c[1].0 > 0.485, "x moves a tenth of the pointer: {c:?}");
    assert!(c[1].1 > 0.51 && c[1].1 < 0.525, "y moves a tenth of the pointer: {c:?}");
}

fn click_widget(h: &mut Headless, id: &str, count: u64) {
    let r = h.request("ui.clickWidget", json!({"id": id, "count": count}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.step();
}

const S_CURVE: [[f64; 2]; 4] = [[0.0, 0.0], [0.25, 0.15], [0.75, 0.85], [1.0, 1.0]];

#[test]
fn double_clicking_a_channel_resets_only_that_channel() {
    let mut h = curve_open("master");
    exec(&mut h, "develop.curve", json!({"channel": "master", "points": S_CURVE}));
    exec(&mut h, "develop.curve", json!({"channel": "green", "points": S_CURVE}));
    h.step();
    click_widget(&mut h, "curveChannel:green", 2);
    let c = develop(&h).curve;
    assert!(c.green.is_empty(), "green resets: {:?}", c.green);
    assert_eq!(c.master.len(), 4, "the other channels stay");
    assert_eq!(h.app.ui.curve_channel, "green");
}

#[test]
fn reset_button_resets_every_curve() {
    let mut h = curve_open("red");
    for ch in ["master", "red", "blue"] {
        exec(&mut h, "develop.curve", json!({"channel": ch, "points": S_CURVE}));
    }
    exec(&mut h, "develop.set", json!({"control": "curve.highlights", "value": -40}));
    h.step();
    click_widget(&mut h, "button:curveReset", 1);
    let c = develop(&h).curve;
    assert_eq!(c, lightcraft_develop::ToneCurve::default());
}

#[test]
fn point_curve_preset_dropdown_applies_and_saves() {
    let mut h = curve_open("master");
    click_widget(&mut h, "dropdown:curvePreset", 1);
    click_widget(&mut h, "curvePreset:Medium Contrast", 1);
    let c = develop(&h).curve;
    assert_eq!(c.master.len(), 5, "the preset's S-curve: {:?}", c.master);
    assert!(c.master[1].y < 0.25 && c.master[3].y > 0.75);
    // shape it further, then save it from the dropdown (name prompt)
    exec(&mut h, "develop.curve", json!({"channel": "blue", "points": [[0.0, 0.08], [1.0, 1.0]]}));
    h.step();
    click_widget(&mut h, "dropdown:curvePreset", 1);
    click_widget(&mut h, "curvePresetMenu:save", 1);
    let mut dlg = h.app.ui.dialog.take().expect("a name prompt opens");
    match &mut dlg {
        crate::state::Dialog::TextPrompt { command, value, .. } => {
            assert_eq!(command, "curve.savePreset");
            *value = "Cool Shadows".into();
        }
        _ => panic!("a name prompt opens"),
    }
    let r = crate::panels::dialogs::confirm_dialog(&mut h.app, &dlg);
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(h.app.session.curve_presets.len(), 1);
    // Linear from the dropdown flattens every channel
    click_widget(&mut h, "dropdown:curvePreset", 1);
    click_widget(&mut h, "curvePreset:Linear", 1);
    let c = develop(&h).curve;
    assert!(c.master.is_empty() && c.blue.is_empty());
    click_widget(&mut h, "dropdown:curvePreset", 1);
    click_widget(&mut h, "curvePreset:Cool Shadows", 1);
    assert_eq!(develop(&h).curve.blue.len(), 2);
}

#[test]
fn dragging_a_point_past_its_neighbour_is_clamped() {
    let mut h = curve_open("red");
    exec(&mut h, "develop.curve", json!({"channel": "red", "points": [[0.0, 0.0], [0.3, 0.3], [0.6, 0.6], [1.0, 1.0]]}));
    h.step();
    let side = curve_side(&mut h);
    // drag the point at 0.3 far to the right (past 0.6)
    let r = h.request("ui.dragWidget", json!({"id": "curve", "fx": 0.3, "fy": 0.7, "dx": 0.5 * side, "dy": 0.0, "steps": 12}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let c = pts(&develop(&h).curve.red);
    assert_eq!(c.len(), 4, "{c:?}");
    assert!(c[1].0 < c[2].0 && c[1].0 > 0.55, "clamped just left of its neighbour: {c:?}");
    assert_eq!(c[2], (0.6, 0.6), "the neighbour stays: {c:?}");
}

/// A targeted-adjustment tool takes over clicks and drags on the photo, so turning it on says so
/// (and how to leave), and Esc leaves it: one left on by mistake looked like a frozen canvas.
#[test]
fn targeted_adjustment_announces_itself_and_esc_turns_it_off() {
    let mut h = curve_open("master");
    let r = h.request("ui.clickWidget", json!({"id": "icon:tat-curve"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!(h.app.ui.tool, "tat:curve");
    assert!(h.app.ui.toast.as_ref().is_some_and(|t| t.0.contains("Esc")), "{:?}", h.app.ui.toast);
    let r = h.request("ui.key", json!({"key": "esc"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(h.app.ui.tool.is_empty(), "Esc turns the tool off: {:?}", h.app.ui.tool);
    assert!(matches!(h.app.ui.view, crate::state::ViewMode::Detail), "the first Esc only leaves the tool");
}

/// Dragging a point whose neighbours are closer than the editor's 0.02 spacing (two clicks side
/// by side, or a curve from a sidecar or an agent) clamped it between bounds that had crossed,
/// which panics: the app went down mid-drag. The point now stays between its neighbours.
#[test]
fn dragging_a_point_between_close_neighbours_does_not_panic() {
    let mut h = curve_open("master");
    let close = [[0.0, 0.0], [0.5, 0.5], [0.508, 0.6], [0.515, 0.3], [1.0, 1.0]];
    exec(&mut h, "develop.curve", json!({"channel": "master", "points": close}));
    h.step();
    let side = curve_side(&mut h);
    let r = h.request("ui.dragWidget", json!({"id": "curve", "fx": 0.508, "fy": 0.4, "dx": 0.05 * side, "dy": -0.1 * side, "steps": 8}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let c = pts(&develop(&h).curve.master);
    assert_eq!(c.len(), 5, "{c:?}");
    assert!(c.windows(2).all(|w| w[0].0 <= w[1].0), "the points stay in order: {c:?}");
    assert!(c[2].0 > 0.5 && c[2].0 < 0.515, "the dragged point stays between its neighbours: {c:?}");
}

/// A point close to a neighbour (points from a file) keeps its place when it is dragged down: it was put midway
/// between two close neighbours, or a full gap away from one, which changed the curve sideways too. A drag towards the
/// close neighbour doesn't bring it any closer.
#[test]
fn dragging_a_crowded_point_down_leaves_it_at_its_x() {
    for (next, dx) in [(0.515, 0.0), (0.8, 0.0), (0.515, -0.05), (0.8, -0.05)] {
        let mut h = curve_open("master");
        let points = [[0.0, 0.0], [0.5, 0.2], [0.502, 0.6], [next, 0.9], [1.0, 1.0]];
        exec(&mut h, "develop.curve", json!({"channel": "master", "points": points}));
        h.step();
        let side = curve_side(&mut h);
        let r = h.request("ui.dragWidget", json!({"id": "curve", "fx": 0.502, "fy": 0.4, "dx": dx * side, "dy": 0.1 * side, "steps": 8}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        let c = pts(&develop(&h).curve.master);
        assert!(c[2].1 < 0.55, "the point was dragged down: {c:?}");
        // (to the right, as near as the pointer's own place on the graph)
        let right = c[2].0 - 0.502;
        assert!(right > -1e-6 && right < 0.003, "and not sideways: {c:?}");
        assert_eq!((c[1], c[3].0), ((0.5, 0.2), next), "the neighbours stay: {c:?}");
    }
}

/// A hand that wobbles to the side and back brings a crowded point back to where it was.
#[test]
fn a_crowded_point_goes_back_to_its_x_within_a_drag() {
    let mut h = curve_open("master");
    let points = [[0.0, 0.0], [0.5, 0.2], [0.502, 0.6], [0.8, 0.9], [1.0, 1.0]];
    exec(&mut h, "develop.curve", json!({"channel": "master", "points": points}));
    h.step();
    let r = curve_graph_rect(&mut h);
    let at = |x: f32, y: f32| egui::pos2(r[0] + x * r[2], r[1] + (1.0 - y) * r[3]);
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    h.events.extend([egui::Event::PointerMoved(at(0.502, 0.6)), button(at(0.502, 0.6), true)]);
    h.step();
    let mut seen = vec![];
    for (x, y) in [(0.55, 0.55), (0.6, 0.5), (0.502, 0.45), (0.502, 0.4)] {
        h.events.push(egui::Event::PointerMoved(at(x, y)));
        h.step();
        seen.push(develop(&h).curve.master[2].x);
    }
    h.events.push(button(at(0.502, 0.4), false));
    h.step();
    let c = pts(&develop(&h).curve.master);
    assert!(seen.iter().any(|x| *x > 0.55) && c[2].1 < 0.5, "the point followed the pointer: {seen:?} {c:?}");
    let right = c[2].0 - 0.502;
    assert!(right > -1e-6 && right < 0.003, "and is back at its x: {c:?}");
}

/// Points an agent sends out of order are stored in the order the curve runs, so the editor's
/// neighbours are the curve's.
#[test]
fn curve_points_from_an_agent_are_stored_in_order() {
    let mut h = curve_open("green");
    exec(&mut h, "develop.curve", json!({"channel": "green", "points": [[0.0, 0.0], [0.7, 0.8], [0.3, 0.2], [1.0, 1.0]]}));
    h.step();
    assert_eq!(pts(&develop(&h).curve.green), vec![(0.0, 0.0), (0.3, 0.2), (0.7, 0.8), (1.0, 1.0)]);
    let side = curve_side(&mut h);
    let r = h.request("ui.dragWidget", json!({"id": "curve", "fx": 0.3, "fy": 0.8, "dx": 0.6 * side, "dy": 0.0, "steps": 8}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let c = pts(&develop(&h).curve.green);
    assert!(c[1].0 < c[2].0, "dragged up to its neighbour, not past it: {c:?}");
}

/// Detail view with the Masking panel on a new radial mask (selected) and its Curve group open.
fn mask_curve_open() -> (Headless, u32) {
    let services = Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 2600.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, "panel.masking", json!({}));
    exec(&mut h, "mask.add", json!({"kind": "radial"}));
    let mask = h.app.session.active_mask.expect("the new mask is selected");
    h.step();
    h.step();
    click_widget(&mut h, "section:maskCurve", 1);
    h.step();
    (h, mask)
}

fn mask_curve(h: &Headless, id: u32) -> lightcraft_develop::PointCurves {
    develop(h).masks.iter().find(|m| m.id == id).expect("the mask").curve.clone()
}

#[test]
fn a_masks_curve_editor_edits_that_masks_curve_only() {
    let (mut h, mask) = mask_curve_open();
    assert!(h.app.ui.mask_group_open("maskCurve"), "the Curve group opens");
    let r = h.request("ui.widgets", json!({"filter": "maskCurve"}), T);
    let ids: Vec<String> = r["result"].as_array().unwrap().iter().filter_map(|w| w["id"].as_str().map(str::to_string)).collect();
    for id in ["maskCurve", "maskCurveChannel:master", "maskCurveChannel:red", "maskCurveChannel:green", "maskCurveChannel:blue"] {
        assert!(ids.iter().any(|x| x == id), "{id} on screen: {ids:?}");
    }
    assert!(!ids.iter().any(|x| x == "maskCurveChannel:parametric"), "no parametric curve in a mask: {ids:?}");
    // dragging the middle of the RGB curve up adds a point to the mask's curve, in one undo step
    let r = h.request("ui.widgets", json!({"filter": "maskCurve"}), T);
    let side = r["result"].as_array().unwrap().iter().find(|w| w["id"] == "maskCurve").unwrap()["rect"][2].as_f64().unwrap();
    let undo_before = h.app.session.undo.len();
    let r = h.request("ui.dragWidget", json!({"id": "maskCurve", "fx": 0.5, "fy": 0.5, "dx": 0.0, "dy": -0.2 * side, "steps": 12}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let c = pts(&mask_curve(&h, mask).master);
    assert_eq!(c.len(), 3, "{c:?}");
    assert!((c[1].0 - 0.5).abs() < 0.03 && (c[1].1 - 0.7).abs() < 0.03, "{c:?}");
    assert_eq!(h.app.session.undo.len(), undo_before + 1, "one undo step per drag");
    assert_eq!(develop(&h).curve, lightcraft_develop::ToneCurve::default(), "the Tone Curve stays linear");
    // `mask: null` edits the photo's Tone Curve
    exec(&mut h, "develop.curve", json!({"channel": "master", "points": [[0.0, 0.05], [1.0, 1.0]], "mask": null}));
    assert_eq!(develop(&h).curve.master.len(), 2, "mask: null is the Tone Curve");
    // another channel, then double-click resets only it
    click_widget(&mut h, "maskCurveChannel:red", 1);
    assert_eq!(h.app.ui.mask_curve_channel, "red");
    assert_eq!(h.app.ui.curve_channel, "parametric", "the Tone Curve's channel is remembered apart");
    exec(&mut h, "develop.curve", json!({"channel": "red", "points": S_CURVE, "mask": mask}));
    h.step();
    click_widget(&mut h, "maskCurveChannel:red", 2);
    let c = mask_curve(&h, mask);
    assert!(c.red.is_empty() && c.master.len() == 3, "only red resets: {c:?}");
}

#[test]
fn a_masks_curve_takes_the_point_curve_presets_and_resets() {
    let (mut h, mask) = mask_curve_open();
    click_widget(&mut h, "dropdown:maskCurvePreset", 1);
    click_widget(&mut h, "maskCurvePreset:Strong Contrast", 1);
    let c = mask_curve(&h, mask);
    assert_eq!(c.master.len(), 5, "the preset's S-curve: {c:?}");
    assert!(develop(&h).curve.master.is_empty(), "applied to the mask, not the photo");
    // saving from the mask's dropdown saves the mask's curve
    exec(&mut h, "develop.curve", json!({"channel": "blue", "points": [[0.0, 0.08], [1.0, 1.0]], "mask": mask}));
    h.step();
    click_widget(&mut h, "dropdown:maskCurvePreset", 1);
    click_widget(&mut h, "maskCurvePresetMenu:save", 1);
    let mut dlg = h.app.ui.dialog.take().expect("a name prompt opens");
    match &mut dlg {
        crate::state::Dialog::TextPrompt { command, value, params, .. } => {
            assert_eq!(command, "curve.savePreset");
            assert_eq!(params["mask"], mask, "{params}");
            *value = "Mask Look".into();
        }
        _ => panic!("a name prompt opens"),
    }
    let r = crate::panels::dialogs::confirm_dialog(&mut h.app, &dlg);
    assert!(r.is_ok(), "{r:?}");
    h.step();
    let saved = h.app.session.curve_presets.iter().find(|p| p.name == "Mask Look").expect("saved").clone();
    assert_eq!((saved.master.len(), saved.blue.len()), (5, 2));
    // the Reset button under the graph resets the mask's whole curve
    click_widget(&mut h, "button:maskCurveReset", 1);
    assert!(mask_curve(&h, mask).is_empty());
}

/// A mask's Curve follows the overlay rules of its sliders (`panels::detail::overlay_mask`): a mask whose only
/// setting is its curve shows its effect rather than its overlay (the photo's Tone Curve doesn't count), and a drag on
/// its curve hides even an overlay switched on with O until the point is let go.
#[test]
fn a_masks_curve_is_judged_without_the_overlay() {
    use crate::panels::detail::view_overlay;
    use lightcraft_pipeline::Overlay;
    let (mut h, mask) = mask_curve_open();
    let shown = |h: &mut Headless| {
        h.app.ui.mask_hover = None;
        h.app.ui.mask_hover_prev = None;
        matches!(view_overlay(&h.app, &develop(h)), Overlay::Mask { .. })
    };
    assert!(shown(&mut h), "a new mask without settings shows its overlay");
    exec(&mut h, "develop.curve", json!({"channel": "master", "points": S_CURVE, "mask": null}));
    assert!(!develop(&h).curve.master.is_empty() && shown(&mut h), "a Tone Curve edit is no setting of the mask: its overlay stays");
    exec(&mut h, "develop.curve", json!({"channel": "master", "points": S_CURVE, "mask": mask}));
    assert!(!shown(&mut h), "with a curve it shows its effect");
    let r = h.request("ui.key", json!({"key": "o"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(shown(&mut h), "O shows it");
    // press on the curve's middle and drag: ui.pointer takes positions relative to the photo
    h.step();
    let img = h.app.image_rect.expect("the photo on screen");
    let graph = h.app.widgets.iter().find(|(id, _)| id == "maskCurve").expect("the mask's curve").1;
    let at = |kind: &str, dy: f32| json!({"kind": kind, "x": (graph.center().x - img.left()) / img.width(), "y": (graph.center().y + dy - img.top()) / img.height()});
    for event in [at("down", 0.0), at("move", -6.0), at("move", -12.0)] {
        let r = h.request("ui.pointer", json!({"events": [event]}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
    }
    assert!(!shown(&mut h), "nothing shows while a point of the mask's curve is dragged");
    let r = h.request("ui.pointer", json!({"events": [at("up", -12.0)]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(shown(&mut h), "it comes back when the point is let go");
}

/// The pointer on the mask's curve graph, `dy` points from its middle.
fn on_mask_curve(h: &mut Headless, kind: &str, graph: egui::Rect, dy: f32) {
    let img = h.app.image_rect.expect("the photo on screen");
    let (x, y) = ((graph.center().x - img.left()) / img.width(), (graph.center().y + dy - img.top()) / img.height());
    let r = h.request("ui.pointer", json!({"events": [{"kind": kind, "x": x, "y": y}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
}

/// A drag of a point of a mask's Curve belongs to that mask. When another mask is selected, the group folds or the
/// panel closes during it, it ends there as one undo step, and the rest of the gesture changes nothing.
#[test]
fn a_mask_curve_drag_ends_with_its_mask_or_its_editor() {
    for ending in ["another mask", "group folded", "panel closed"] {
        let (mut h, first) = mask_curve_open();
        exec(&mut h, "mask.add", json!({"kind": "radial"}));
        let second = h.app.session.active_mask.expect("the new mask is selected");
        assert_ne!(first, second);
        exec(&mut h, "mask.select", json!({"id": first}));
        h.step();
        h.step();
        let graph = h.app.widgets.iter().find(|(id, _)| id == "maskCurve").expect("the mask's curve").1;
        let undo_before = h.app.session.undo.len();
        for (kind, dy) in [("down", 0.0), ("move", -10.0), ("move", -20.0)] {
            on_mask_curve(&mut h, kind, graph, dy);
        }
        assert!(h.app.session.interaction_serial().is_some() && h.app.ui.mask_curve_drag.is_some(), "{ending}: a drag is under way");
        let dragged = mask_curve(&h, first);
        assert_eq!(dragged.master.len(), 3, "{ending}: {dragged:?}");
        match ending {
            "another mask" => {
                exec(&mut h, "mask.select", json!({"id": second}));
            }
            "group folded" => h.app.ui.toggle_mask_group("maskCurve"),
            _ => h.app.ui.right = crate::state::RightPanel::Edit,
        }
        h.step();
        h.step();
        assert_eq!(h.app.session.interaction_serial(), None, "{ending}: the interaction is closed");
        assert!(h.app.ui.mask_curve_drag.is_none() && h.app.ui.dragging_control.is_none(), "{ending}");
        for (kind, dy) in [("move", -60.0), ("move", -90.0), ("up", -90.0)] {
            on_mask_curve(&mut h, kind, graph, dy);
        }
        assert!(mask_curve(&h, second).is_empty(), "{ending}: the other mask's curve is untouched");
        assert_eq!(mask_curve(&h, first), dragged, "{ending}: the drag's own mask keeps what it did");
        assert_eq!(h.app.session.undo.len(), undo_before + 1, "{ending}: one undo step");
        exec(&mut h, "edit.undo", json!({}));
        assert!(mask_curve(&h, first).is_empty(), "{ending}");
    }
}

#[test]
fn clicking_to_add_a_point_puts_it_on_the_curve() {
    let mut h = curve_open("master");
    exec(&mut h, "develop.curve", json!({"channel": "master", "points": [[0.0, 0.0], [1.0, 1.0]]}));
    h.step();
    // a click a few points below the straight line adds a point on it: the curve doesn't move
    let r = h.request("ui.clickWidget", json!({"id": "curve", "fx": 0.3, "fy": 0.72}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let c = pts(&develop(&h).curve.master);
    assert_eq!(c.len(), 3, "{c:?}");
    assert!((c[1].0 - 0.3).abs() < 0.01, "x follows the click: {c:?}");
    assert!((c[1].1 - c[1].0).abs() < 1e-9, "the new point sits on the line: {c:?}");

    // on a bent curve the new point takes the curve's value at the clicked x
    exec(&mut h, "develop.curve", json!({"channel": "master", "points": S_CURVE}));
    h.step();
    let before = lightcraft_color::spline::MonotoneCurve::new(&S_CURVE.map(|[x, y]| (x, y)));
    let r = h.request("ui.clickWidget", json!({"id": "curve", "fx": 0.5, "fy": 0.4}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let c = pts(&develop(&h).curve.master);
    assert_eq!(c.len(), 5, "{c:?}");
    assert!((c[2].1 - before.eval(c[2].0)).abs() < 1e-9, "the new point sits on the curve: {c:?}");
}

/// A click, or a drag begun, on empty graph level with a point but too far above or below it to
/// grab it, used to add a second point on top of the first, closer than a drag lets two points get
/// (0.01): the curve fell off a cliff between them. Nothing is added now (and a refused drag
/// leaves no `develop` interaction open); a point clear of the others is added as before.
#[test]
fn a_point_is_not_added_on_top_of_another() {
    let mut h = curve_open("master");
    exec(&mut h, "develop.curve", json!({"channel": "master", "points": [[0.0, 0.0], [0.5, 0.5], [1.0, 1.0]]}));
    h.step();
    let undo_before = h.app.session.undo.len();
    // level with the point at 0.5, a third of the graph above it
    let r = h.request("ui.clickWidget", json!({"id": "curve", "fx": 0.502, "fy": 0.2}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!(pts(&develop(&h).curve.master).len(), 3, "a click above the point adds nothing");
    let r = h.request("ui.dragWidget", json!({"id": "curve", "fx": 0.498, "fy": 0.2, "dx": 0.0, "dy": 20.0, "steps": 8}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!(pts(&develop(&h).curve.master).len(), 3, "nor does a drag started there");
    assert_eq!(h.app.session.undo.len(), undo_before, "and neither is an edit");
    // clear of the other points: added, as before
    let r = h.request("ui.clickWidget", json!({"id": "curve", "fx": 0.6, "fy": 0.2}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let c = pts(&develop(&h).curve.master);
    assert_eq!(c.len(), 4, "{c:?}");
    assert!(c.windows(2).all(|w| w[1].0 - w[0].0 >= 0.0099), "no two points closer than the drag's minimum: {c:?}");
}

/// The settings the parametric graph is drawn from: two neighbouring regions pushed opposite ways,
/// where the raw sum of their bumps folds back on itself before the renderer's running maximum
/// straightens it out.
fn folded_regions() -> lightcraft_develop::ToneCurve {
    lightcraft_develop::ToneCurve { shadows: 90.0, darks: -80.0, lights: -70.0, highlights: 60.0, ..Default::default() }
}

/// The bare sum of the four region bumps is not monotone, so the drawn curve needs the renderer's
/// running maximum: this is the shape that made the graph disagree with the sliders.
#[test]
fn the_parametric_model_is_monotone_where_the_bare_sum_of_bumps_is_not() {
    let c = folded_regions();
    let raw = |x: f64| {
        let s = [0.0, c.split_shadows / 100.0, c.split_mid / 100.0, c.split_highlights / 100.0, 1.0];
        let amounts = [c.shadows, c.darks, c.lights, c.highlights];
        let mut d = 0.0;
        for i in 0..4 {
            let (a, b) = (s[i], s[i + 1]);
            let (ctr, half) = ((a + b) / 2.0, (b - a) * 0.75 + 0.05);
            let t = ((x - ctr) / half).clamp(-1.0, 1.0);
            d += amounts[i] / 100.0 * 0.22 * (0.5 + 0.5 * (t * std::f64::consts::PI).cos());
        }
        x + d * 4.0 * x * (1.0 - x)
    };
    assert!((0..=64).any(|i| raw(i as f64 / 64.0) > raw((i + 1) as f64 / 64.0)), "the shape folds back, or it proves nothing");
    let model = ParametricCurve::new(&c);
    let mut prev = f64::MIN;
    for i in 0..=256 {
        let y = model.at(i as f64 / 256.0);
        assert!(y >= prev - 1e-12, "the model never folds back, at {i}: {y} < {prev}");
        prev = y;
    }
}

/// What the graph *paints* is the model the renderer computes from the sliders. They used to be two
/// copies of the formula and the panel's copy was missing the renderer's monotone pass, so the drawn
/// line could fold back while the renderer straightened it: the graph and the sliders below it
/// disagreed. This reads the painted line itself, not the function behind it.
#[test]
fn the_parametric_graph_paints_the_model_the_renderer_uses() {
    let mut h = curve_open("parametric");
    let c = folded_regions();
    for (control, value) in [("curve.shadows", c.shadows), ("curve.darks", c.darks), ("curve.lights", c.lights), ("curve.highlights", c.highlights)] {
        exec(&mut h, "develop.set", json!({"control": control, "value": value}));
    }
    h.step();
    h.step();
    let settings = develop(&h).curve;
    assert_eq!(settings, c, "the sliders hold the folded shape");
    let model = graph(&h);
    let rect = curve_graph_rect(&mut h);
    let painted = painted_param_curve(&h, rect);
    assert!(model.is_fitted(), "the demo photo is on the latest process, which renders the fitted regions");
    let mut checked = 0;
    for i in 0..=24 {
        let x = i as f64 / 24.0;
        let want = model.at(x);
        let got = painted(x);
        assert!((got - want).abs() < 0.02, "the painted curve is the renderer's at {x}: painted {got}, model {want}");
        checked += 1;
    }
    assert_eq!(checked, 25);
    // and the shape really does fold back before the monotone pass, so this proves something
    assert!(model.at(0.6) > model.at(0.3), "the region bumps still bend the curve");
}

/// The graph rect as `[left, top, width, height]` plus a reader for the painted curve's height at a
/// graph fraction (0 = the bottom of the graph, 1 = the top).
fn curve_graph_rect(h: &mut Headless) -> [f32; 4] {
    let r = h.request("ui.widgets", json!({"filter": "curve"}), T);
    let w = r["result"].as_array().unwrap().iter().find(|w| w["id"] == "curve").cloned().unwrap_or_else(|| panic!("curve widget on screen: {r}"));
    let v = w["rect"].as_array().unwrap();
    std::array::from_fn(|i| v[i].as_f64().unwrap() as f32)
}

/// A reader for the height of the painted parametric curve at a graph fraction. The curve is the
/// wide grey path the graph draws; the histogram is a mesh and the grid lines are single segments.
fn painted_param_curve(h: &Headless, r: [f32; 4]) -> impl Fn(f64) -> f64 {
    let points = h
        .view
        .painted_shapes()
        .into_iter()
        .find_map(|s| match s {
            egui::Shape::Path(p) if p.points.len() > 32 && (p.stroke.width - 2.0).abs() < 0.1 => Some(p.points),
            _ => None,
        })
        .unwrap_or_else(|| panic!("the parametric curve line is painted"));
    move |x: f64| {
        let want_x = r[0] + x as f32 * r[2];
        let q = points
            .iter()
            .min_by(|a, b| (a.x - want_x).abs().total_cmp(&(b.x - want_x).abs()))
            .copied()
            .unwrap_or_else(|| panic!("the curve has points"));
        ((r[1] + r[3] - q.y) / r[3]).clamp(0.0, 1.0) as f64
    }
}

/// The tone the parametric graph paints at `x`, read by value from the painted line. Stepped first
/// so the panel has drawn the state the command left behind.
fn painted_tone(h: &mut Headless, x: f64) -> f64 {
    h.step();
    h.step();
    let r = curve_graph_rect(h);
    painted_param_curve(h, r)(x)
}

/// Where the midtones sit on a linear curve: a point well inside the Lights region, so lifting
/// Lights bends the line there.
const MID: f64 = 0.625;

/// Reset restores the four sliders *and* puts the graph back to the straight diagonal, as one state.
#[test]
fn reset_clears_the_sliders_and_the_graph_together() {
    let mut h = curve_open("parametric");
    let straight = painted_tone(&mut h, MID);
    assert!((straight - MID).abs() < 0.02, "a fresh parametric curve is the diagonal: {straight}");
    exec(&mut h, "develop.set", json!({"control": "curve.lights", "value": 60}));
    let bent = painted_tone(&mut h, MID);
    assert!(bent > MID + 0.02, "the graph follows the slider up: {bent}");
    let undo_before = h.app.session.undo.len();
    click_widget(&mut h, "button:curveReset", 1);
    let c = develop(&h).curve;
    assert_eq!(c, lightcraft_develop::ToneCurve::default(), "Reset puts every slider and split back: {c:?}");
    let flat = painted_tone(&mut h, MID);
    assert!((flat - MID).abs() < 0.02, "and the graph is the diagonal again: {flat}");
    assert_eq!(h.app.session.undo.len(), undo_before + 1, "Reset is one undo step");
}

/// Undo after a Reset brings back both the slider and the graph: the state the graph draws is the
/// state Undo restores, so the two can never be left showing different things.
#[test]
fn undo_restores_the_slider_and_the_graph_together() {
    let mut h = curve_open("parametric");
    exec(&mut h, "develop.set", json!({"control": "curve.lights", "value": 60}));
    let bent = painted_tone(&mut h, MID);
    assert!(bent > MID + 0.02, "the graph is bent: {bent}");
    click_widget(&mut h, "button:curveReset", 1);
    assert_eq!(develop(&h).curve, lightcraft_develop::ToneCurve::default(), "reset first");
    exec(&mut h, "edit.undo", json!({}));
    let c = develop(&h).curve;
    assert_eq!(c.lights, 60.0, "Undo brings the slider back: {c:?}");
    let again = painted_tone(&mut h, MID);
    assert!(again > MID + 0.02, "and the graph is bent with it, not left flat: {again}");
    // redo puts the diagonal back, and the graph follows that too
    exec(&mut h, "edit.redo", json!({}));
    assert_eq!(develop(&h).curve, lightcraft_develop::ToneCurve::default(), "redo restores the reset");
    let flat = painted_tone(&mut h, MID);
    assert!((flat - MID).abs() < 0.02, "the graph is flat with the sliders: {flat}");
}

/// One graph drag that bends several regions at once is one undo step: Ctrl+Z takes back the whole
/// gesture, not the last slider it happened to touch.
#[test]
fn one_graph_drag_that_moves_several_regions_is_one_undo_step() {
    let mut h = curve_open("parametric");
    exec(&mut h, "develop.set", json!({"control": "curve.lights", "value": 40}));
    exec(&mut h, "develop.set", json!({"control": "curve.darks", "value": -40}));
    let before = develop(&h).curve;
    let undo_before = h.app.session.undo.len();
    // drag the Lights slider's own track, the way a graph handle writes it: begin, live updates, end
    exec(&mut h, "develop.beginInteraction", json!({"label": "Parametric Curve"}));
    for v in [45, 55, 70, 85] {
        exec(&mut h, "develop.set", json!({"control": "curve.lights", "value": v}));
    }
    exec(&mut h, "develop.endInteraction", json!({}));
    let after = develop(&h).curve;
    assert_eq!(after.lights, 85.0, "the drag ended at its last value: {after:?}");
    assert_ne!(after, before, "the drag changed the state");
    assert_eq!(h.app.session.undo.len(), undo_before + 1, "the whole drag is one step, not one per frame");
    exec(&mut h, "edit.undo", json!({}));
    assert_eq!(develop(&h).curve, before, "undo takes back the whole gesture at once");
}

/// The screen point where a drag should grab the curve: graph fraction `fx`, on the line itself.
fn on_curve(r: [f32; 4], g: &ParametricGraph, fx: f32) -> [f32; 2] {
    let y = g.at(fx as f64);
    [r[0] + fx * r[2], r[1] + (1.0 - y as f32) * r[3]]
}

/// Dragging the curve itself bends the region under the pointer and moves that region's slider with
/// it, live. The graph draws no handles, so the only thing to grab is the line.
#[test]
fn dragging_the_curve_moves_the_region_slider() {
    let mut h = curve_open("parametric");
    exec(&mut h, "develop.set", json!({"control": "curve.lights", "value": 60}));
    h.step();
    let r = curve_graph_rect(&mut h);
    let c = develop(&h).curve;
    let g = graph(&h);
    let undo_before = h.app.session.undo.len();
    // grab the line inside the Lights window (x = 0.625) and pull it down
    let [x, y] = on_curve(r, &g, 0.625);
    let d = h.request("ui.drag", json!({"x": x, "y": y, "toX": x, "toY": y + 0.08 * r[3], "steps": 8}), T);
    assert_eq!(d["ok"], true, "{d}");
    h.step();
    let after = develop(&h).curve;
    assert!(after.lights < 60.0, "the Lights slider follows the line down: {}", after.lights);
    assert!(after.lights > 0.0, "and lands on a value, not at the bottom: {}", after.lights);
    assert_eq!((after.shadows, after.darks, after.highlights), (0.0, 0.0, 0.0), "the other regions stay put: {after:?}");
    assert_eq!(after.split_shadows, c.split_shadows, "and the splits are untouched");
    assert_eq!(h.app.session.undo.len(), undo_before + 1, "one undo step for the whole drag");
    // the graph really is redrawn below where the line was
    let graph = curve_graph_rect(&mut h);
    let painted = painted_param_curve(&h, graph)(0.625);
    let before_level = g.at(0.625);
    assert!(painted < before_level - 0.02, "the painted line followed the drag down: {painted} vs before {before_level}");
    // and lands where the hand is: at most 0.08 lower, and at least that less the drag threshold (6 points), which
    // swallows the hand's first steps (how many depends on how the framework starts a drag)
    let moved = before_level - painted;
    let threshold = 6.0 / r[3] as f64;
    assert!(moved < 0.08 + 0.006 && moved > 0.08 - threshold - 0.006, "the line moved {moved} for a hand motion of 0.08");
    // and Undo takes the whole gesture back to where it started
    exec(&mut h, "edit.undo", json!({}));
    assert_eq!(develop(&h).curve, c, "undo restores the value the drag started from");
}

/// A horizontal drag on the curve (zero vertical motion) changes no region amount, even when
/// neighbouring regions contribute heavily to the curve at the grabbed position (AlexChambers report:
/// Darks=60, Lights=0 grabbed at x=0.51 used to jump Lights to 45 with zero vertical motion).
#[test]
fn a_horizontal_drag_with_zero_vertical_motion_changes_nothing() {
    let mut h = curve_open("parametric");
    exec(&mut h, "develop.set", json!({"control": "curve.darks", "value": 60}));
    h.step();
    let before = develop(&h).curve;
    assert_eq!(before.darks, 60.0);
    assert_eq!(before.lights, 0.0);
    let r = curve_graph_rect(&mut h);
    let [x, y] = on_curve(r, &graph(&h), 0.51);
    // Drag purely horizontally from x=0.51: dx = 20 px, dy = 0
    let d = h.request("ui.drag", json!({"x": x, "y": y, "toX": x + 20.0, "toY": y, "steps": 6}), T);
    assert_eq!(d["ok"], true, "{d}");
    h.step();
    let after = develop(&h).curve;
    assert_eq!(after.lights, 0.0, "horizontal motion preserves Lights=0: {}", after.lights);
    assert_eq!(after.darks, 60.0, "Darks is preserved: {}", after.darks);
    assert_eq!(after, before, "horizontal drag changes nothing: {after:?}");
}

/// Dragging up bends the region the other way, so the gesture is not just "downwards works".
#[test]
fn dragging_the_curve_up_raises_the_region_slider() {
    let mut h = curve_open("parametric");
    let r = curve_graph_rect(&mut h);
    let g = graph(&h);
    // x = 0.375 is inside the Darks window
    let [x, y] = on_curve(r, &g, 0.375);
    let d = h.request("ui.drag", json!({"x": x, "y": y, "toX": x, "toY": y - 0.08 * r[3], "steps": 8}), T);
    assert_eq!(d["ok"], true, "{d}");
    h.step();
    let after = develop(&h).curve;
    assert!(after.darks > 0.0, "the Darks slider follows the line up: {}", after.darks);
    assert_eq!((after.shadows, after.lights, after.highlights), (0.0, 0.0, 0.0), "the other regions stay put: {after:?}");
    assert!(graph(&h).at(0.375) > g.at(0.375), "the curve is drawn bent up at the Darks region");
}

/// Which region a drag moves is decided by where on the line it is grabbed: the same drag gesture
/// four times over grabs four different sliders.
#[test]
fn the_region_dragged_is_the_one_under_the_pointer() {
    for (fx, control, region) in
        [(0.125_f32, "curve.shadows", 0usize), (0.375, "curve.darks", 1), (0.625, "curve.lights", 2), (0.875, "curve.highlights", 3)]
    {
        let mut h = curve_open("parametric");
        let r = curve_graph_rect(&mut h);
        let g = graph(&h);
        assert_eq!(g.region_at(fx as f64), region, "x = {fx} belongs to {control}");
        let [x, y] = on_curve(r, &g, fx);
        let d = h.request("ui.drag", json!({"x": x, "y": y, "toX": x, "toY": y - 0.06 * r[3], "steps": 6}), T);
        assert_eq!(d["ok"], true, "{d}");
        h.step();
        let after = develop(&h).curve;
        let moved = after.shadows + after.darks + after.lights + after.highlights;
        let want = match region {
            0 => after.shadows,
            1 => after.darks,
            2 => after.lights,
            _ => after.highlights,
        };
        assert!(want > 0.0, "grabbing at {fx} raises {control}: {after:?}");
        assert!((moved - want).abs() < 1e-9, "and nothing else moved: {after:?}");
    }
}

/// A drag that starts away from the line is not a graph gesture at all: nothing moves and no undo
/// step is made (the graph is not a "click anywhere to bend" surface).
#[test]
fn a_parametric_drag_off_the_line_changes_nothing() {
    let mut h = curve_open("parametric");
    exec(&mut h, "develop.set", json!({"control": "curve.lights", "value": 40}));
    h.step();
    let before = develop(&h).curve;
    let undo = h.app.session.undo.len();
    let r = curve_graph_rect(&mut h);
    // a corner of the graph, far above the line
    let d = h.request(
        "ui.drag",
        json!({"x": r[0] + 0.06 * r[2], "y": r[1] + 0.06 * r[3], "toX": r[0] + 0.2 * r[2], "toY": r[1] + 0.3 * r[3], "steps": 6}),
        T,
    );
    assert_eq!(d["ok"], true, "{d}");
    h.step();
    assert_eq!(develop(&h).curve, before, "no control moved");
    assert_eq!(h.app.session.undo.len(), undo, "and no undo step was made");
}

/// Hovering the line names the region a press there would move (and offers the grab cursor), so the
/// graph says which slider it is about to change before the drag starts.
#[test]
fn hovering_the_line_names_the_region_it_would_move() {
    let mut h = curve_open("parametric");
    exec(&mut h, "develop.set", json!({"control": "curve.lights", "value": 60}));
    h.step();
    let r = curve_graph_rect(&mut h);
    let [x, y] = on_curve(r, &graph(&h), 0.625);
    let q = h.request("ui.move", json!({"x": x, "y": y}), T);
    assert_eq!(q["ok"], true, "{q}");
    h.step();
    assert_eq!(h.last_cursor, egui::CursorIcon::Grab, "the line offers a grab: {:?}", h.last_cursor);
    // the slider rows also paint "Lights", so compare with a frame away from the line
    let lights = |h: &Headless| h.painted_text().iter().filter(|t| t.contains("Lights")).count();
    let hovered = lights(&h);
    // well above the line there is no grab and no name
    let q = h.request("ui.move", json!({"x": x, "y": r[1] + 0.06 * r[3]}), T);
    assert_eq!(q["ok"], true, "{q}");
    h.step();
    assert_eq!(h.last_cursor, egui::CursorIcon::Default, "away from the line there is nothing to grab: {:?}", h.last_cursor);
    assert!(hovered > lights(&h), "hovering names the slider it would move: {hovered} vs {} away", lights(&h));
}

/// A point's level on the region's curve and its slider amount are inverses, so a drag puts the line
/// exactly where the hand is, at whatever point on the graph it was grabbed. A level the region
/// cannot reach saturates rather than jumping.
#[test]
fn a_curve_level_and_its_amount_are_inverses() {
    let c = lightcraft_develop::ToneCurve { shadows: 20.0, lights: 40.0, ..Default::default() };
    let model = ParametricCurve::new(&c);
    for region in 0..4 {
        let centre = model.region_x(region);
        let (_, upper) = model.region_window(region);
        // the region's window centre, and a point off-centre inside the same window
        for x in [centre, centre + (upper - centre) * 0.5] {
            for amount in [-100.0, -40.0, 0.0, 30.0, 100.0] {
                let level = model.handle_level_at(region, amount, x);
                let back = model.amount_at_level(region, level, x);
                assert!((back - amount).abs() <= 1.0, "region {region} at {x}: {amount} → {level} → {back}");
            }
        }
    }
    let centre = model.region_x(3);
    assert_eq!(model.amount_at_level(3, 1.0, centre), 100.0, "a level above the region's reach saturates high");
    assert_eq!(model.amount_at_level(3, 0.0, centre), -100.0, "and one below saturates low");
}

/// The four regions tile the graph: every position belongs to exactly one of them, in order, so a
/// drag anywhere on the line moves exactly one slider and the one the pointer is over.
#[test]
fn the_four_regions_tile_the_graph() {
    let model = ParametricCurve::new(&lightcraft_develop::ToneCurve::default());
    assert_eq!(model.region_at(0.0), 0, "black is the darkest region");
    assert_eq!(model.region_at(1.0), 3, "white is the lightest");
    assert_eq!(model.region_at(0.2), 0, "below the first split");
    assert_eq!(model.region_at(0.3), 1, "between the first two splits");
    assert_eq!(model.region_at(0.6), 2);
    assert_eq!(model.region_at(0.8), 3);
    let mut prev = model.region_at(0.0);
    for i in 0..=100 {
        let r = model.region_at(i as f64 / 100.0);
        assert!(r >= prev, "the regions never go backwards: {r} after {prev}");
        prev = r;
    }
}

/// Keep native decode and render jobs, but bound the fixture's work: settling a whole demo library
/// also waits for unrelated procedural thumbnails and neighbour previews on slow CI machines.
fn curve_input_open() -> Headless {
    use lightcraft_catalog::{Op, Photo, PhotoId, Source};
    use std::sync::Arc;

    let mut session = lightcraft_engine::Session::new();
    let mut files = std::collections::HashMap::new();
    for id in 1..=2 {
        let path = format!("curve-{id}.png");
        let pixels = lightcraft_raster::Rgba8::from_fn(64, 48, |x, y| [(x * 3 + 20) as u8, (y * 4 + 10) as u8, (id * 60) as u8, 255]);
        let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&pixels), &Default::default()).unwrap();
        files.insert(path.clone(), bytes);
        let photo = Photo::new(PhotoId(id), Source::File { path: path.clone() }, &path, "PNG", 64, 48, "2026-10-22");
        session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    session.media.file_loader = Some(Arc::new(move |path, edge, _| {
        let bytes = files.get(path).ok_or_else(|| format!("unknown curve fixture: {path}"))?;
        lightcraft_engine::files::load_bytes(bytes, edge)
    }));
    session.execute("library.select", &json!({"ids": [1], "active": 1})).unwrap();
    curve_open_with(session, "master")
}

#[test]
fn curve_input_backdrop_stays_steady_while_its_output_and_upstream_edits_change() {
    use crate::render::Slot;
    let mut h = curve_input_open();
    assert!(h.settle(T), "curve fixture still pending: {:?}", h.app.renderer.pending_slots());
    let before = h.app.renderer.curve_histogram.clone().unwrap();
    let output = h.app.renderer.textures.get(&Slot::Main).unwrap().histogram.clone();
    exec(&mut h, "develop.curve", json!({"channel":"master", "points":[[0,0],[0.25,0.7],[1,1]]}));
    assert!(h.settle(T));
    assert_eq!(h.app.renderer.curve_histogram.as_ref(), Some(&before));
    assert_ne!(h.app.renderer.textures.get(&Slot::Main).unwrap().histogram, output);
    assert!(h.painted_text().iter().any(|s| s == "Sampled input"));
    click_widget(&mut h, "curveChannel:red", 1);
    assert!(h.settle(T));
    let red = h.app.renderer.curve_histogram.clone().unwrap();
    assert_ne!(red.1, before.1);
    assert_ne!(red.2, before.2, "red's input includes the changed master curve");
    exec(&mut h, "develop.set", json!({"control":"light.exposure", "value":1}));
    assert!(h.settle(T));
    assert_ne!(h.app.renderer.curve_histogram.as_ref().unwrap().2, red.2);
    click_widget(&mut h, "curveChannel:parametric", 1);
    assert!(h.settle(T));
    let parametric = h.app.renderer.curve_histogram.clone().unwrap();
    exec(&mut h, "develop.set", json!({"control":"curve.shadows", "value":60}));
    assert!(h.settle(T));
    assert_eq!(h.app.renderer.curve_histogram.as_ref(), Some(&parametric));
}

#[test]
fn curve_input_shows_loading_failure_and_no_photo_without_reusing_a_backdrop() {
    use crate::headless::RenderGate;
    use crate::render::Slot;
    use std::{cell::Cell, rc::Rc};
    let mut h = curve_input_open();
    assert!(h.settle(T), "curve fixture still pending: {:?}", h.app.renderer.pending_slots());
    assert!(h.painted_text().iter().any(|t| t == "Sampled input"));
    let before = h.app.renderer.curve_histogram.clone().expect("a real input histogram before the gate");
    assert_eq!(Some(before.0), h.app.session.active());
    let open = Rc::new(Cell::new(false));
    h.app.renderer.set_offload(Box::new(RenderGate::failing(open.clone(), |s| s == Slot::CurveHistogram)));
    exec(&mut h, "develop.set", json!({"control":"light.exposure", "value":1}));
    h.step();
    assert!(h.app.renderer.is_pending(Slot::CurveHistogram));
    assert_eq!(h.app.renderer.curve_histogram.as_ref(), Some(&before), "the old result remains cached while its replacement is pending");
    assert!(h.painted_text().iter().any(|t| t == "Loading input histogram..."));
    assert!(!h.painted_text().iter().any(|t| t == "Sampled input"));
    exec(&mut h, "library.select", json!({"ids":[2], "active":2}));
    h.step();
    assert!(h.app.renderer.is_pending(Slot::CurveHistogram));
    assert!(h.painted_text().iter().any(|t| t == "Loading input histogram..."));
    assert!(!h.painted_text().iter().any(|t| t == "Sampled input"));
    open.set(true);
    assert!(h.settle(T));
    assert!(!h.app.renderer.is_pending(Slot::CurveHistogram));
    assert!(h.app.renderer.failure_of(Slot::CurveHistogram, lightcraft_catalog::PhotoId(2)).is_some());
    assert_eq!(h.app.renderer.curve_histogram.as_ref(), Some(&before), "a failed replacement must not expose the cached backdrop");
    assert!(h.painted_text().iter().any(|t| t == "Input histogram unavailable"));
    assert!(!h.painted_text().iter().any(|t| t == "Sampled input"));
    exec(&mut h, "library.select", json!({"ids":[]}));
    assert!(h.settle(T));
    assert!(h.app.session.active().is_none());
    assert!(!h.painted_text().iter().any(|t| t.contains("input histogram") || t == "Sampled input"));
}

#[test]
fn review_unknown_curve_channel_uses_point_input_and_default_stays_parametric() {
    let mut h = curve_input_open();
    exec(&mut h, "develop.set", json!({"control":"curve.shadows", "value":60}));
    assert!(h.settle(T));
    let point = h.app.renderer.curve_histogram.clone().unwrap();
    h.app.ui.curve_channel = "unknown-saved-channel".into();
    h.step();
    assert!(h.settle(T));
    assert_eq!(h.app.renderer.curve_histogram.as_ref(), Some(&point), "unknown channels draw the Point curve and must sample its input");
    h.app.ui.curve_channel = crate::state::UiState::default().curve_channel;
    assert_eq!(h.app.ui.curve_channel, "parametric");
    h.step();
    assert!(h.settle(T));
    let parametric = h.app.renderer.curve_histogram.clone().unwrap();
    assert_ne!(parametric.1, point.1);
    assert_ne!(parametric.2, point.2);
    assert!(h.painted_text().iter().any(|s| s == "Sampled input"));
}

// Review of #987: a brush mask past its dab budget fails the input sample, as it fails the preview,
// and the backdrop shows its unavailable state instead of a sample of a mask missing later strokes
#[test]
fn an_over_budget_brush_mask_leaves_the_input_histogram_unavailable() {
    use crate::render::Slot;
    use lightcraft_catalog::PhotoId;
    use lightcraft_develop::{BrushStroke, Mask, MaskComponent, MaskShape};
    let mut h = curve_input_open();
    assert!(h.settle(T), "curve fixture still pending: {:?}", h.app.renderer.pending_slots());
    let before = h.app.renderer.curve_histogram.clone().expect("a real input histogram before the brush");
    // ten far-flung strokes, 640,000 dabs each at 256 px: past the mask's budget of two million
    let far = BrushStroke {
        points: vec![lightcraft_geom::Point::new(-4000.0, 0.5), lightcraft_geom::Point::new(4000.0, 0.5)],
        size: 0.05,
        ..Default::default()
    };
    let component = MaskComponent { name: None, op: Default::default(), invert: false, shape: MaskShape::Brush { strokes: vec![far; 10] } };
    let mut edit = (*h.app.session.develop_of(PhotoId(1)).unwrap()).clone();
    edit.masks.push(Mask { visible: true, components: vec![component], ..Default::default() });
    h.app.session.set_develop(PhotoId(1), edit, "brush").unwrap();
    assert!(h.settle(T), "still pending: {:?}", h.app.renderer.pending_slots());
    let failure = h.app.renderer.failure_of(Slot::CurveHistogram, PhotoId(1)).unwrap_or_default();
    assert!(failure.contains("dabs"), "{failure}");
    assert_eq!(h.app.renderer.curve_histogram.as_ref(), Some(&before), "the rejected request stores no sample");
    assert!(h.painted_text().iter().any(|t| t == "Input histogram unavailable"));
    assert!(!h.painted_text().iter().any(|t| t == "Sampled input"));
}

// Review of #987: the backdrop follows the selected channel, so a screen reader hears which channel
// is selected. The caption, which a background sample changes away from focus, stays one live node
// whose text changes in place: that change is what the platform adapters read out.
#[test]
fn curve_channels_report_the_selection_and_the_input_caption_is_a_live_region() {
    use crate::headless::RenderGate;
    use crate::render::Slot;
    use egui::accesskit::{Live, NodeId, Toggled, TreeUpdate};
    use std::{cell::Cell, rc::Rc};
    fn tree(h: &Headless) -> &TreeUpdate {
        h.view.accesskit.as_ref().expect("AccessKit is on")
    }
    fn channel(h: &Headless, ch: &str) -> Option<Toggled> {
        let name = format!("Curve channel {ch}");
        let node = tree(h).nodes.iter().find(|(_, n)| n.label() == Some(name.as_str()));
        node.unwrap_or_else(|| panic!("{name} has no node")).1.toggled()
    }
    // the caption's node, its text and live setting, and the focused node
    fn caption(h: &Headless) -> (NodeId, String, Option<Live>, NodeId) {
        const STATUSES: [&str; 3] = ["Sampled input", "Loading input histogram...", "Input histogram unavailable"];
        let tree = tree(h);
        let (id, node) = tree.nodes.iter().find(|(_, n)| n.value().is_some_and(|v| STATUSES.contains(&v))).expect("the caption has a node");
        (*id, node.value().unwrap_or_default().to_string(), node.live(), tree.focus)
    }
    let mut h = curve_input_open();
    h.view.ctx.enable_accesskit();
    assert!(h.settle(T), "curve fixture still pending: {:?}", h.app.renderer.pending_slots());
    assert_eq!((channel(&h, "master"), channel(&h, "red")), (Some(Toggled::True), Some(Toggled::False)));
    click_widget(&mut h, "curveChannel:red", 1);
    assert!(h.settle(T));
    assert_eq!((channel(&h, "master"), channel(&h, "red")), (Some(Toggled::False), Some(Toggled::True)), "the selection follows the click");
    let sampled = caption(&h);
    assert_eq!(sampled.2, Some(Live::Polite), "the caption is a live region");
    let open = Rc::new(Cell::new(false));
    h.app.renderer.set_offload(Box::new(RenderGate::failing(open.clone(), |s| s == Slot::CurveHistogram)));
    exec(&mut h, "develop.set", json!({"control":"light.exposure", "value":1}));
    h.step();
    let loading = caption(&h);
    open.set(true);
    assert!(h.settle(T));
    let unavailable = caption(&h);
    for (before, after) in [(&sampled, &loading), (&loading, &unavailable)] {
        assert_eq!((after.0, after.2, after.3), (before.0, before.2, before.3), "the same live node, and the focus stays: {before:?} then {after:?}");
        assert_ne!(after.1, before.1, "its text changes, which is what a screen reader hears");
    }
}

/// A hand on the graph, one frame at a time (60 per simulated second): where the tests below lift a
/// rocking finger, `ui.drag` would only ever move the pointer at an even pace.
struct Hand<'a> {
    h: &'a mut Headless,
    at: [f32; 2],
}

impl<'a> Hand<'a> {
    fn press(h: &'a mut Headless, at: [f32; 2]) -> Self {
        h.events.extend([egui::Event::PointerMoved(egui::pos2(at[0], at[1])), button(at, true)]);
        h.step();
        Self { h, at }
    }

    /// `frames` frames moving by `dy` points in all.
    fn slide(&mut self, dy: f32, frames: usize) -> &mut Self {
        for _ in 0..frames {
            self.at[1] += dy / frames as f32;
            self.h.events.push(egui::Event::PointerMoved(egui::pos2(self.at[0], self.at[1])));
            self.h.step();
        }
        self
    }

    /// `frames` frames with the finger resting.
    fn rest(&mut self, frames: usize) -> &mut Self {
        for _ in 0..frames {
            self.h.step();
        }
        self
    }

    fn lift(&mut self) {
        self.h.events.push(button(self.at, false));
        self.h.step();
        self.h.step();
    }

    /// A last move of `dy` points and the release, in one frame.
    fn lift_after(&mut self, dy: f32) {
        self.at[1] += dy;
        self.h.events.push(egui::Event::PointerMoved(egui::pos2(self.at[0], self.at[1])));
        self.lift();
    }
}

fn button(at: [f32; 2], pressed: bool) -> egui::Event {
    egui::Event::PointerButton { pos: egui::pos2(at[0], at[1]), button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }
}

/// A rocking finger that lifts springs back, and its contact point slides up for a few frames before
/// the click ends (#4228): the parametric drag ends on the amount the hand rested at, as one undo step.
#[test]
fn lifting_the_finger_after_a_rest_keeps_the_rested_amount() {
    let mut h = curve_open("parametric");
    exec(&mut h, "develop.set", json!({"control": "curve.lights", "value": 60}));
    h.step();
    let before = develop(&h).curve;
    let undo_before = h.app.session.undo.len();
    let r = curve_graph_rect(&mut h);
    let g = graph(&h);
    let mut hand = Hand::press(&mut h, on_curve(r, &g, 0.625));
    hand.slide(30.0, 10).rest(12);
    let rested = develop(hand.h).curve.lights;
    assert!(rested < 60.0, "the drag pulled Lights down: {rested}");
    // the lift: 20 pt back up in four frames (67 ms), as measured on a trackpad
    hand.slide(-20.0, 4);
    assert!(develop(hand.h).curve.lights > rested, "the jerk itself still shows while the click is held");
    hand.lift();
    let after = develop(&h).curve;
    assert_eq!(after.lights, rested, "the release keeps what the hand rested at, not the jerk");
    assert_eq!(h.app.session.undo.len(), undo_before + 1, "one undo step for the gesture");
    exec(&mut h, "edit.undo", json!({}));
    assert_eq!(develop(&h).curve, before, "undo takes the whole gesture back");
}

/// The same for a point of the point curve, which follows the pointer's position, not its motion.
#[test]
fn lifting_the_finger_after_a_rest_leaves_the_point_where_it_rested() {
    let mut h = curve_open("master");
    exec(&mut h, "develop.curve", json!({"channel": "master", "points": [[0.0, 0.0], [0.5, 0.5], [1.0, 1.0]]}));
    h.step();
    let undo_before = h.app.session.undo.len();
    let r = curve_graph_rect(&mut h);
    let mut hand = Hand::press(&mut h, [r[0] + 0.5 * r[2], r[1] + 0.5 * r[3]]);
    hand.slide(30.0, 10).rest(12);
    let rested = pts(&develop(hand.h).curve.master);
    assert!(rested[1].1 < 0.45, "the drag pulled the point down: {rested:?}");
    hand.slide(-20.0, 4);
    assert!(pts(&develop(hand.h).curve.master)[1].1 > rested[1].1, "the jerk itself still moves the point while the click is held");
    hand.lift();
    assert_eq!(pts(&develop(&h).curve.master), rested, "the point stays where the hand rested");
    assert_eq!(h.app.session.undo.len(), undo_before + 1, "one undo step for the gesture");
}

/// egui starts a drag only once the pointer has passed its threshold, so a pull of one frame lands
/// the drag's first frame already where the hand then rests: the rest still counts as coming after
/// a move, on both curves.
#[test]
fn a_rest_right_after_a_one_frame_pull_still_drops_the_jerk() {
    let mut h = curve_open("parametric");
    exec(&mut h, "develop.set", json!({"control": "curve.lights", "value": 60}));
    h.step();
    let r = curve_graph_rect(&mut h);
    let g = graph(&h);
    let mut hand = Hand::press(&mut h, on_curve(r, &g, 0.625));
    hand.slide(30.0, 1).rest(12);
    let rested = develop(hand.h).curve.lights;
    assert!(rested < 60.0, "the pull moved Lights: {rested}");
    hand.slide(-20.0, 4).lift();
    assert_eq!(develop(&h).curve.lights, rested, "parametric: the release keeps the rested amount");

    let mut h = curve_open("master");
    exec(&mut h, "develop.curve", json!({"channel": "master", "points": [[0.0, 0.0], [0.5, 0.5], [1.0, 1.0]]}));
    h.step();
    let r = curve_graph_rect(&mut h);
    let mut hand = Hand::press(&mut h, [r[0] + 0.5 * r[2], r[1] + 0.5 * r[3]]);
    hand.slide(30.0, 1).rest(12);
    let rested = pts(&develop(hand.h).curve.master);
    hand.slide(-20.0, 4).lift();
    assert_eq!(pts(&develop(&h).curve.master), rested, "point curve: the point stays where the hand rested");
}

/// The release's own frame moves nothing on the graph, but how far the pointer went in it still
/// counts: past a jerk's reach, the motion is the hand's and the drag keeps its last held value.
#[test]
fn a_release_frame_that_goes_farther_than_a_jerk_keeps_the_last_value() {
    let mut h = curve_open("parametric");
    exec(&mut h, "develop.set", json!({"control": "curve.lights", "value": 60}));
    h.step();
    let r = curve_graph_rect(&mut h);
    let g = graph(&h);
    let mut hand = Hand::press(&mut h, on_curve(r, &g, 0.625));
    hand.slide(30.0, 10).rest(12).slide(-20.0, 4);
    let held = develop(hand.h).curve.lights;
    hand.lift_after(-crate::widgets::release_settle::JERK_DISTANCE);
    assert_eq!(develop(&h).curve.lights, held, "parametric: the release keeps the last held amount");

    let mut h = curve_open("master");
    exec(&mut h, "develop.curve", json!({"channel": "master", "points": [[0.0, 0.0], [0.5, 0.5], [1.0, 1.0]]}));
    h.step();
    let r = curve_graph_rect(&mut h);
    let mut hand = Hand::press(&mut h, [r[0] + 0.5 * r[2], r[1] + 0.5 * r[3]]);
    hand.slide(30.0, 10).rest(12).slide(-20.0, 4);
    let held = pts(&develop(hand.h).curve.master);
    hand.lift_after(-crate::widgets::release_settle::JERK_DISTANCE);
    assert_eq!(pts(&develop(&h).curve.master), held, "point curve: the point stays where it was last held");
}

/// Picking another photo while the click is held ends the drag's interaction: the release does not
/// put the first photo's rested value onto the second.
#[test]
fn changing_the_photo_before_the_release_leaves_the_new_photo_alone() {
    for channel in ["parametric", "master"] {
        let mut h = curve_open(channel);
        if channel == "parametric" {
            exec(&mut h, "develop.set", json!({"control": "curve.lights", "value": 60}));
        } else {
            exec(&mut h, "develop.curve", json!({"channel": "master", "points": [[0.0, 0.0], [0.5, 0.5], [1.0, 1.0]]}));
        }
        h.step();
        let first = h.app.session.active().expect("a photo");
        let second = h.app.session.catalog.photos().map(|p| p.id).find(|&id| id != first).expect("a second photo");
        let r = curve_graph_rect(&mut h);
        let at = if channel == "parametric" { on_curve(r, &graph(&h), 0.625) } else { [r[0] + 0.5 * r[2], r[1] + 0.5 * r[3]] };
        let mut hand = Hand::press(&mut h, at);
        hand.slide(30.0, 10).rest(12).slide(-20.0, 3);
        // no frame in between, so the release still comes within a jerk of the rest
        hand.h.app.run("library.select", json!({"ids": [second.0], "active": second.0})).unwrap();
        let before = develop(hand.h).curve;
        hand.lift();
        assert_eq!(h.app.session.active(), Some(second), "{channel}");
        assert_eq!(develop(&h).curve, before, "{channel}: the release leaves the new photo's curve alone");
    }
}

/// A curve changed from outside (an automation client) while the click is held is not overwritten
/// with the rested point at the release, after the jerk or before the drag moves on.
#[test]
fn a_curve_changed_from_outside_during_the_hold_is_not_overwritten_at_the_release() {
    let start = json!({"channel": "master", "points": [[0.0, 0.0], [0.5, 0.5], [1.0, 1.0]]});
    let outside = json!({"channel": "master", "points": [[0.0, 0.0], [0.25, 0.3], [0.75, 0.8], [1.0, 1.0]]});

    // changed after the jerk, just before the release
    let mut h = curve_open("master");
    exec(&mut h, "develop.curve", start.clone());
    h.step();
    let r = curve_graph_rect(&mut h);
    let mut hand = Hand::press(&mut h, [r[0] + 0.5 * r[2], r[1] + 0.5 * r[3]]);
    hand.slide(30.0, 10).rest(12).slide(-20.0, 3);
    hand.h.app.run("develop.curve", outside.clone()).unwrap();
    let set = pts(&develop(hand.h).curve.master);
    assert_eq!(set.len(), 4, "the outside change took: {set:?}");
    hand.lift();
    assert_eq!(pts(&develop(&h).curve.master), set, "the list stays as it was set");

    // changed during the rest, with the drag carrying on over it
    let mut h = curve_open("master");
    exec(&mut h, "develop.curve", start);
    h.step();
    let r = curve_graph_rect(&mut h);
    let mut hand = Hand::press(&mut h, [r[0] + 0.5 * r[2], r[1] + 0.5 * r[3]]);
    hand.slide(30.0, 10).rest(6);
    hand.h.app.run("develop.curve", outside).unwrap();
    hand.rest(6).slide(-20.0, 3);
    let held = pts(&develop(hand.h).curve.master);
    assert_eq!(held.len(), 4, "the drag carries on over the new list: {held:?}");
    hand.lift();
    assert_eq!(pts(&develop(&h).curve.master), held, "the release keeps what was last held");
}

/// A drag that keeps moving until the click ends is the hand's own motion: it ends where the pointer
/// was, even when it rested on the way.
#[test]
fn a_drag_that_moves_up_to_the_release_ends_where_the_pointer_was() {
    let mut h = curve_open("parametric");
    exec(&mut h, "develop.set", json!({"control": "curve.lights", "value": 60}));
    h.step();
    let r = curve_graph_rect(&mut h);
    let g = graph(&h);
    let mut hand = Hand::press(&mut h, on_curve(r, &g, 0.625));
    // without a rest; then a rest followed by a pull too long to be a lifting finger
    hand.slide(40.0, 6);
    let moving = develop(hand.h).curve.lights;
    hand.lift();
    assert_eq!(develop(&h).curve.lights, moving, "a drag without a rest ends on its last frame");
    let g = graph(&h);
    let mut hand = Hand::press(&mut h, on_curve(r, &g, 0.625));
    let pull = crate::widgets::release_settle::JERK_DISTANCE + 40.0;
    assert!(pull < 0.5 * r[3], "the pull stays on the graph: {pull} of {}", r[3]);
    hand.slide(-10.0, 4).rest(12).slide(-pull, 6);
    let pulled = develop(hand.h).curve.lights;
    hand.lift();
    assert_eq!(develop(&h).curve.lights, pulled, "a quick pull after a pause is kept");
}
