//! The colour space the scopes measure in (#5362): one setting shared by the vectorscope, the waveform and the
//! pixel readout, set by `view.vectorscope` / `view.waveform` `space` and by either scope's settings menu.

use std::time::Duration;

use lightcraft_engine::pipeline::OutputSpace;
use serde_json::json;

use crate::headless::Headless;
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
    h.settle(SETTLE);
    h
}

fn run(h: &mut Headless, command: &str, params: serde_json::Value) -> serde_json::Value {
    h.request("engine.execute", json!({"command": command, "params": params}), T)
}

fn widget(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| *r)
}

/// The space is one setting: set through either command it is reported by both and asked for by the scopes' next
/// render, which keeps the soft proof; a bad one errors and changes nothing.
#[test]
fn the_space_is_shared_and_asked_for_with_the_proof() {
    let mut h = edit_panel();
    let id = h.app.session.visible_cloned()[0];
    let r = run(&mut h, "view.vectorscope", json!({"show": true}));
    assert_eq!(r["result"]["space"], "srgb", "sRGB unless chosen: {r}");
    let r = run(&mut h, "view.vectorscope", json!({"space": "displayP3"}));
    assert_eq!(r["result"]["space"], "displayP3", "{r}");
    assert_eq!(r["result"]["show"], true, "a setting alone keeps it shown: {r}");
    let r = run(&mut h, "view.waveform", json!({"show": true}));
    assert_eq!(r["result"]["space"], "displayP3", "the other scope reports the same space: {r}");
    h.app.ui.soft_proof = true;
    let (space, proof) = crate::panels::scopes::requested(&mut h.app, id).expect("a request");
    assert_eq!(space, OutputSpace::DisplayP3, "the scopes' render is in that space");
    assert!(proof.is_some(), "and still soft-proofed");
    for (command, bad) in [
        ("view.vectorscope", json!({"space": "proPhoto"})),
        ("view.vectorscope", json!({"space": "lab"})),
        ("view.waveform", json!({"space": 3})),
        ("view.waveform", json!({"space": "rec2020", "gain": 3})),
    ] {
        let r = run(&mut h, command, bad.clone());
        assert_eq!(r["ok"], false, "{bad} refused: {r}");
        assert_eq!(h.app.ui.scope_space, OutputSpace::DisplayP3, "{bad} changed nothing");
    }
    let r = run(&mut h, "view.waveform", json!({"space": "srgb"}));
    assert_eq!(r["result"]["space"], "srgb", "{r}");
}

/// A measurement of another space is not drawn against the chosen one's graticule: after the space changes, the
/// scope waits for a measurement in the new space.
#[test]
fn a_measurement_of_another_space_is_never_shown() {
    let mut h = edit_panel();
    run(&mut h, "view.vectorscope", json!({"show": true}));
    h.settle(SETTLE);
    let id = h.app.session.visible_cloned()[0];
    assert!(crate::panels::scopes::measured_now(&h.app, id), "measured in sRGB");
    h.app.ui.scope_space = OutputSpace::Rec2020;
    assert!(!crate::panels::scopes::measured_now(&h.app, id), "the sRGB measurement is not one of Rec. 2020");
    h.settle(SETTLE);
    assert!(crate::panels::scopes::measured_now(&h.app, id), "measured again in the new space");
    assert!(h.app.renderer.scope_frame.as_ref().is_some_and(|f| f.space == OutputSpace::Rec2020));
}

/// The vectorscope's settings menu offers the spaces; choosing one runs the command, so the waveform follows, and
/// the header names the space.
#[test]
fn the_settings_menu_chooses_the_space() {
    let mut h = edit_panel();
    run(&mut h, "view.vectorscope", json!({"show": true}));
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "button:vectorscopeSettings"}), T);
    assert_eq!(r["ok"], true, "the settings button is on screen: {r}");
    h.settle(SETTLE);
    for space in crate::state::SCOPE_SPACES {
        assert!(widget(&h, &format!("vectorscopeSpace:{}", space.id())).is_some(), "a row for {space:?}");
    }
    let r = h.request("ui.clickWidget", json!({"id": "vectorscopeSpace:displayP3"}), T);
    assert_eq!(r["ok"], true, "the row is reachable: {r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.scope_space, OutputSpace::DisplayP3);
    let r = run(&mut h, "view.waveform", json!({"show": true}));
    assert_eq!(r["result"]["space"], "displayP3", "{r}");
}

/// A key pressed through the automation interface (`ui.key`), as a script or an agent sends it.
fn key(h: &mut Headless, name: &str) {
    let r = h.request("ui.key", json!({"key": name}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..3 {
        h.step();
    }
}

fn hit_id(h: &Headless, name: &str) -> egui::Id {
    h.app.widget_hits.iter().rev().find(|(w, _)| w == name).map(|(_, hit)| hit.id).unwrap_or_else(|| panic!("no hit for {name}"))
}

fn focused(h: &Headless) -> Option<egui::Id> {
    craft::ui::runtime::focus::focused_rec(&h.view.ctx).map(|focus| focus.stop.id)
}

fn menu_open(h: &Headless) -> bool {
    craft::ui::runtime::overlay::any_open(&h.view.ctx, craft::ui::runtime::overlay::OpenFilter::Keys)
}

/// Whether the accessibility tree reports the node named `label` as checked (`Toggled::True`); `None` when no node
/// of that name reports a checked state at all.
fn reports_checked(h: &Headless, label: &str) -> Option<bool> {
    let tree = craft::ui::runtime::windows::WindowHost::of(&h.view.ctx).access_tree(egui::ViewportId::ROOT).expect("AccessKit is on");
    tree.update()
        .nodes
        .iter()
        .map(|(_, node)| node)
        .filter(|node| node.label().is_some_and(|name| name == label))
        .find_map(|node| node.toggled().map(|t| t == egui::accesskit::Toggled::True))
}

/// By keyboard alone: Tab to the settings button and Enter opens the menu, the arrows reach the Display P3 row, Enter
/// chooses it (the menu stays open), the accessibility tree shows it checked and sRGB not, and Escape closes the menu
/// with the focus back on the button.
#[test]
fn the_space_rows_work_by_keyboard_and_report_which_is_checked() {
    let mut h = edit_panel();
    h.view.ctx.enable_accesskit();
    run(&mut h, "view.vectorscope", json!({"show": true}));
    h.settle(SETTLE);
    let button = hit_id(&h, "button:vectorscopeSettings");
    let mut seen = Vec::new();
    for _ in 0..120 {
        if focused(&h) == Some(button) {
            break;
        }
        key(&mut h, "Tab");
        seen.push(focused(&h));
    }
    assert_eq!(focused(&h), Some(button), "Tab never reached the settings button; it visited {seen:?}");
    assert!(!menu_open(&h));
    key(&mut h, "Enter");
    assert!(menu_open(&h), "Enter on the settings button opens the menu");
    h.settle(SETTLE);
    assert_eq!(reports_checked(&h, "sRGB"), Some(true), "sRGB is the checked space at first");
    assert_eq!(reports_checked(&h, "Display P3"), Some(false));

    let row = hit_id(&h, "vectorscopeSpace:displayP3");
    for _ in 0..40 {
        if focused(&h) == Some(row) {
            break;
        }
        key(&mut h, "ArrowDown");
    }
    assert_eq!(focused(&h), Some(row), "the arrow keys reach the Display P3 row");
    key(&mut h, "Enter");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.scope_space, OutputSpace::DisplayP3);
    assert!(menu_open(&h), "choosing a space keeps the menu open");
    assert_eq!(reports_checked(&h, "Display P3"), Some(true), "the chosen row reports checked");
    assert_eq!(reports_checked(&h, "sRGB"), Some(false), "the one left does not");

    key(&mut h, "Escape");
    assert!(!menu_open(&h), "Escape closes the menu");
    assert_eq!(focused(&h), Some(button), "the focus is back on the settings button");
}

#[test]
fn vectorscope_orientation_by_keyboard_moves_the_targets_and_saves_the_choice() {
    let mut h = edit_panel();
    h.view.ctx.enable_accesskit();
    let cmd = "view.vectorscope";
    run(&mut h, cmd, json!({"show": true}));
    h.settle(SETTLE);
    let center = widget(&h, "vectorscope").unwrap().center();
    let red = |h: &Headless| widget(h, "vectorscopeTarget:red").unwrap().center();
    let initial = red(&h);
    let skin = widget(&h, "vectorscopeSkin").unwrap();
    let r = h.request("ui.clickWidget", json!({"id": "button:vectorscopeSettings"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(reports_checked(&h, "Red on the Right"), Some(false));
    let row = hit_id(&h, "vectorscopeOrientation");
    for _ in 0..40 {
        if focused(&h) == Some(row) {
            break;
        }
        key(&mut h, "ArrowDown");
    }
    assert_eq!(focused(&h), Some(row));
    key(&mut h, "Enter");
    h.settle(SETTLE);
    assert_eq!(reports_checked(&h, "Red on the Right"), Some(true));
    key(&mut h, "Escape");
    assert!(red(&h).x > center.x && (red(&h).y - center.y).abs() < 0.1);
    assert_ne!(widget(&h, "vectorscopeSkin").unwrap(), skin);
    let saved = serde_json::to_value(&h.app.ui).unwrap();
    let restored = serde_json::from_value::<crate::UiState>(saved).unwrap().sanitized();
    assert_eq!(restored.vectorscope.orientation, crate::state::VectorscopeOrientation::RedRight);
    let invalid = run(&mut h, cmd, json!({"orientation": "unknown", "show": false}));
    assert_eq!(invalid["ok"], false, "{invalid}");
    assert_eq!(h.app.ui.vectorscope, restored.vectorscope);
    let reply = run(&mut h, cmd, json!({"orientation": "standard"}));
    assert_eq!(reply["result"]["show"], true, "{reply}");
    h.settle(SETTLE);
    assert!(red(&h).distance(initial) < 0.1);
}

/// When the render in a newly chosen space fails, the scope says it can't be had instead of measuring for ever, and
/// still doesn't draw the old space's plot.
#[test]
fn a_failed_render_in_the_new_space_is_reported() {
    use std::{cell::Cell, rc::Rc};

    use crate::headless::RenderGate;
    use crate::render::Slot;
    let mut h = edit_panel();
    run(&mut h, "view.vectorscope", json!({"show": true}));
    h.settle(SETTLE);
    let id = h.app.session.visible_cloned()[0];
    assert!(crate::panels::scopes::measured_now(&h.app, id), "measured in sRGB");
    h.app.renderer.set_offload(Box::new(RenderGate::failing(Rc::new(Cell::new(true)), |s| s == Slot::Scopes)));
    run(&mut h, "view.vectorscope", json!({"space": "displayP3"}));
    h.settle(SETTLE);
    assert!(h.app.renderer.scope_frame.as_ref().is_some_and(|f| f.space == OutputSpace::Srgb), "only the sRGB frame is kept");
    assert!(!crate::panels::scopes::measured_now(&h.app, id), "its plot is not drawn against Display P3");
    let painted = h.painted_text();
    assert!(painted.iter().any(|t| t == "No vectorscope for this photo"), "the failure is said: {painted:?}");
    assert!(!painted.iter().any(|t| t == "Measuring…"), "{painted:?}");
}

/// The texts one scope's card paints, drawn alone `width` points wide after `command` `params`, and the widgets it
/// registers.
fn scope_card(width: f32, command: &str, params: serde_json::Value) -> (Vec<egui::epaint::TextShape>, Vec<(String, egui::Rect)>) {
    fn texts(shape: &egui::Shape, out: &mut Vec<egui::epaint::TextShape>) {
        match shape {
            egui::Shape::Text(text) => out.push(text.clone()),
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| texts(s, out)),
            egui::Shape::PaintChunk(chunk) => chunk.iter().for_each(|clipped| texts(&clipped.shape, out)),
            _ => {}
        }
    }
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
    app.run(command, params).unwrap();
    let photo = app.session.active().unwrap();
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    crate::theme::apply(&ctx);
    let (mut painted, mut widgets) = (Vec::new(), Vec::new());
    for frame in 0..3 {
        let raw = crate::headless::HeadlessView::raw_input(egui::vec2(width, 800.0), 1.0, f64::from(frame) / 60.0, vec![]);
        let mut out = ctx.run_ui(raw, |ui| {
            egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| crate::panels::scopes::show(&mut app, ui, photo));
        });
        out.textures_delta.clear();
        painted.clear();
        out.shapes.iter().for_each(|s| texts(&s.shape, &mut painted));
        widgets = crate::widgets::take_registry(&ctx);
    }
    (painted, widgets)
}

/// A colour space's name in a scope's header is never cut, shortened or run under its settings button, also beside
/// the most the header says (4× zoom; RGB at 4× gain), at the panel's narrowest and below.
#[test]
fn the_space_name_in_a_scope_header_stays_whole_and_clear_of_the_settings_button() {
    for (command, params, button) in [
        ("view.vectorscope", json!({"show": true, "zoom": 4, "space": "adobeRgb"}), "button:vectorscopeSettings"),
        ("view.waveform", json!({"show": true, "channels": "rgb", "gain": 4, "space": "adobeRgb"}), "button:waveformSettings"),
    ] {
        for width in [200.0, 230.0, 250.0, 270.0] {
            let (texts, widgets) = scope_card(width, command, params.clone());
            let name = texts.iter().find(|t| t.galley.job.text == "Adobe RGB (1998)");
            let name = name.unwrap_or_else(|| panic!("{command} at {width}: the space is named in full"));
            assert!(!name.galley.elided, "{command} at {width}: not shortened");
            let settings = widgets.iter().rev().find(|(w, _)| w == button).map(|(_, r)| *r);
            let settings = settings.unwrap_or_else(|| panic!("{command} at {width}: no settings button"));
            let at = name.visual_bounding_rect();
            assert!(!at.intersects(settings), "{command} at {width}: {at:?} runs under the settings button {settings:?}");
            assert!(at.right() <= width, "{command} at {width}: {at:?} is cut off at the card's edge");
        }
    }
}
