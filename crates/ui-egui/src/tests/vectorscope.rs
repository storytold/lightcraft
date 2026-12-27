//! The Vectorscope under the histogram (Window ▸ Vectorscope): shown only when asked for, measured
//! on the photo's sRGB values whatever the display profile, and marking the colour under the
//! pointer while it is over the photo.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::render::Slot;
use crate::state::Scope;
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

fn widget(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| *r)
}

#[test]
fn a_scope_area_does_not_follow_the_same_id_back_between_frames() {
    let files = crate::tests_fixtures::SyntheticLibrary::with_photos("scope-between-frames", 2);
    let mut h = Headless::new(files.app(), [1200.0, 960.0], 1.0);
    let ids = h.app.session.visible_cloned();
    let show = json!({"show":true,"area":[0.0,0.0,0.25,0.5]});
    h.app.run("view.waveform", show).unwrap();
    for id in [ids[1], ids[0]] {
        h.app.run("library.select", json!({"ids":[id]})).unwrap();
    }
    assert!(h.app.ui.scope_region.area.is_none());
}

#[test]
fn opening_a_library_keeps_only_the_area_set_for_its_own_photo() {
    let files = crate::tests_fixtures::SyntheticLibrary::new("scope-library");
    let mut h = Headless::new(files.app(), [1200.0, 960.0], 1.0);
    let id = h.app.session.active().unwrap();
    let photo = h.app.session.catalog.photo(id).unwrap().as_ref().clone();
    h.step();
    let show = json!({"show":true,"area":[0.0,0.0,0.25,0.5]});
    h.app.run("view.waveform", show.clone()).unwrap();
    let dir = files.paths()[0].parent().unwrap();
    h.app.run("app.openLibrary", json!({"path":dir.join("second")})).unwrap();
    h.app.session.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    h.app.run("library.select", json!({"ids":[id]})).unwrap();
    assert!(h.app.ui.scope_region.area.is_none());
    h.app.run("view.waveform", show).unwrap();
    let given = h.app.ui.scope_region.area.unwrap();
    h.step();
    assert_eq!(h.app.ui.scope_region.area, Some(given), "an area set in the new library survives its first frame");
}

#[test]
fn the_geometry_switch_changes_the_frame_of_the_scope_area() {
    let files = crate::tests_fixtures::SyntheticLibrary::new("scope-geometry");
    let mut h = Headless::new(files.app(), [1200.0, 960.0], 1.0);
    h.app.run("develop.set", json!({"control":"geometry.vertical","value":35})).unwrap();
    h.app.run("view.vectorscope", json!({"show":true,"area":[0.0,0.0,0.25,0.5]})).unwrap();
    h.step();
    assert!(h.app.ui.scope_region.area.is_some());
    h.app.run("develop.sectionEnabled", json!({"section":"geometry","enabled":false})).unwrap();
    h.step();
    assert!(h.app.ui.scope_region.area.is_none());
}

#[test]
fn selected_area_drag_remeasures_the_same_frame_for_both_scopes_and_resets() {
    let mut h = edit_panel();
    let ask = |h: &mut Headless, method, params| {
        let reply = h.request(method, params, T);
        assert_eq!(reply["ok"], true, "{reply}");
        h.settle(SETTLE);
        reply["result"].clone()
    };
    ask(&mut h, "engine.execute", json!({"command":"view.vectorscope","params":{"show":true}}));
    let count = |h: &Headless| h.app.renderer.scope_measurement(Scope::Vectorscope).unwrap().vectorscope(1).unwrap().total;
    let all = count(&h);
    let frame = h.app.renderer.scope_frame.as_ref().unwrap().key;
    ask(&mut h, "ui.clickWidget", json!({"id":"button:scopeSelectArea"}));
    let photo = h.app.image_rect.unwrap();
    let from = photo.center() + photo.size() * 0.25;
    let to = photo.center() - photo.size() * 0.25;
    ask(&mut h, "ui.drag", json!({"x":from.x,"y":from.y,"toX":to.x,"toY":to.y}));
    let region = h.app.ui.scope_region.area.unwrap();
    assert!(region.relative([0.5, 0.5]).is_some() && region.relative([0.0, 0.0]).is_none());
    assert_eq!(h.app.renderer.scope_frame.as_ref().unwrap().key, frame, "no new render");
    let selected = count(&h);
    assert!(selected > 0 && selected < all);
    h.view.ctx.enable_accesskit();
    h.step();
    h.step();
    let tree = h.view.accesskit.as_ref().unwrap();
    assert!(tree.nodes.iter().any(|(_, n)| n.label() == Some("Whole Photo") && n.supports_action(egui::accesskit::Action::Focus)));
    ask(&mut h, "ui.set", json!({"filmstrip":false}));
    let settings = ask(&mut h, "engine.execute", json!({"command":"view.waveform","params":{"show":true}}));
    assert_eq!(settings["area"], json!(region));
    let wave_count = |h: &Headless| h.app.renderer.scope_measurement(Scope::Waveform).unwrap().waveform().unwrap().luma.total;
    assert_eq!(wave_count(&h), selected);
    let bad = h.request("engine.execute", json!({"command":"view.waveform","params":{"show":false,"area":[0,1,1,0]}}), T);
    assert_eq!(bad["ok"], false);
    assert_eq!(h.app.ui.scope_region.area, Some(region));
    ask(&mut h, "ui.clickWidget", json!({"id":"button:scopeWhole"}));
    assert_eq!(wave_count(&h), all);
    assert!(h.app.ui.scope_region.area.is_none());
}

/// Whole Photo is drawn only while an area is set, so activating it hands the focus to Select Area….
#[test]
fn whole_photo_hands_its_focus_to_select_area() {
    let mut h = edit_panel();
    let ask = |h: &mut Headless, method, params| {
        let reply = h.request(method, params, T);
        assert_eq!(reply["ok"], true, "{reply}");
        h.settle(SETTLE);
    };
    ask(&mut h, "engine.execute", json!({"command":"view.vectorscope","params":{"show":true}}));
    ask(&mut h, "engine.execute", json!({"command":"view.vectorscope","params":{"area":[0.25,0.25,0.75,0.75]}}));
    assert!(h.app.ui.scope_region.area.is_some());
    h.view.ctx.enable_accesskit();
    h.step();
    ask(&mut h, "ui.clickWidget", json!({"id":"button:scopeWhole"}));
    assert!(h.app.ui.scope_region.area.is_none());
    for _ in 0..5 {
        h.step();
    }
    let tree = h.view.accesskit.as_ref().unwrap();
    let focused = tree.nodes.iter().find(|(id, _)| *id == tree.focus).map(|(_, n)| n.label());
    assert_eq!(focused, Some(Some("Select Area…")), "the focus is on Select Area…");
}

/// While a selection is dragged each frame has a new area, and the measurement of an older one is still drawn
/// rather than a wait; once the pointer stops, the plot is of the final area.
#[test]
fn the_scope_keeps_its_plot_while_a_selected_area_is_dragged() {
    let mut h = edit_panel();
    let ask = |h: &mut Headless, method, params| {
        let reply = h.request(method, params, T);
        assert_eq!(reply["ok"], true, "{reply}");
        h.settle(SETTLE);
    };
    ask(&mut h, "engine.execute", json!({"command":"view.vectorscope","params":{"show":true}}));
    let id = h.app.session.active().unwrap();
    assert!(crate::panels::scopes::measured_now(&h.app, id));
    ask(&mut h, "ui.clickWidget", json!({"id":"button:scopeSelectArea"}));
    let photo = h.app.image_rect.unwrap();
    let from = photo.center() + photo.size() * 0.25;
    let to = photo.center() - photo.size() * 0.25;
    let rx = h.send("ui.drag", json!({"x":from.x,"y":from.y,"toX":to.x,"toY":to.y,"steps":10})).unwrap();
    let (mut frames, mut with_area) = (0, 0);
    let mut seen = std::collections::BTreeSet::new();
    while (!h.app.synthetic.is_empty() || rx.try_recv().is_err() || frames < 3) && frames < 200 {
        h.step();
        frames += 1;
        if let Some(area) = h.app.ui.scope_region.area {
            with_area += 1;
            seen.insert(area.bounds().map(f32::to_bits));
            assert!(crate::panels::scopes::measured_now(&h.app, id), "a plot, not a wait, in frame {frames}");
        }
    }
    assert!(with_area > 2 && seen.len() > 2, "the area changed during the drag: {seen:?}");
    h.settle(SETTLE);
    let area = h.app.ui.scope_region.area;
    assert!(area.is_some());
    let measured = h.app.renderer.scope_measurement(Scope::Vectorscope).unwrap();
    assert_eq!(measured.area, area, "the plot is of the final area");
}

/// Off, it is not drawn and its render is never asked for; on, it sits under the histogram and
/// measures the active photo; off again, it is gone.
#[test]
fn the_vectorscope_shows_under_the_histogram_only_when_asked_for() {
    let mut h = edit_panel();
    assert!(widget(&h, "vectorscope").is_none());
    assert!(h.app.renderer.scope_frame.is_none() && !h.app.renderer.is_pending(Slot::Scopes), "no render while it is off");
    let r = h.request("engine.execute", json!({"command": "view.vectorscope"}), T);
    assert_eq!(r["result"]["show"], true, "{r}");
    h.settle(SETTLE);
    let scope = widget(&h, "vectorscope").expect("the vectorscope is on screen");
    let histogram = widget(&h, "histogram").expect("the histogram is on screen");
    assert!(scope.top() >= histogram.bottom(), "under the histogram: {scope:?} {histogram:?}");
    let active = h.app.session.active();
    let frame = h.app.renderer.scope_frame.as_ref().expect("rendered");
    assert_eq!(Some(frame.photo), active);
    // measured off the UI thread, on that frame
    let measured = h.app.renderer.scope_measurement(Scope::Vectorscope).expect("measured");
    assert_eq!((measured.photo, measured.key), (frame.photo, frame.key));
    assert!(measured.vectorscope(1).is_some_and(|v| v.total > 0));
    // a screen reader finds it by its visible name, as a Tab stop
    h.view.ctx.enable_accesskit();
    h.step();
    h.step();
    let tree = h.view.accesskit.clone().expect("an accessibility tree");
    let node = tree.nodes.iter().map(|(_, n)| n).find(|n| n.label().is_some_and(|l| l.starts_with("Vectorscope"))).expect("a Vectorscope node");
    assert!(node.supports_action(egui::accesskit::Action::Focus), "keyboard-focusable");
    // the skin badge is a Tab stop of its own that says what its band is
    let badge = tree.nodes.iter().map(|(_, n)| n).find(|n| n.label() == Some("Skin tone range")).expect("a skin badge node");
    assert!(badge.supports_action(egui::accesskit::Action::Focus), "keyboard-focusable");
    assert!(badge.description().is_some_and(|d| d.contains("complexion")), "its tooltip: {:?}", badge.description());
    h.request("engine.execute", json!({"command": "view.vectorscope", "params": {"show": false}}), T);
    h.settle(SETTLE);
    assert!(widget(&h, "vectorscope").is_none());
}

/// The scope is measured off the UI thread, one frame at a time: after edits in quick succession
/// it catches up with the newest frame rather than stopping at one it was given earlier.
#[test]
fn the_measurement_catches_up_with_the_newest_frame() {
    let mut h = edit_panel();
    h.request("engine.execute", json!({"command": "view.vectorscope", "params": {"show": true}}), T);
    h.settle(SETTLE);
    let first = h.app.renderer.scope_measurement(Scope::Vectorscope).cloned().expect("measured");
    for value in [20, 40, 60] {
        h.request("engine.execute", json!({"command": "develop.set", "params": {"control": "color.saturation", "value": value}}), T);
        h.step();
    }
    h.settle(SETTLE);
    let frame = h.app.renderer.scope_frame.as_ref().map(|f| f.key).expect("rendered");
    let last = h.app.renderer.scope_measurement(Scope::Vectorscope).cloned().expect("measured");
    assert_ne!(last.key, first.key, "measured again after the edits");
    assert_eq!(last.key, frame, "on the newest frame");
}

/// A wide-gamut display profile changes the pixels the loupe draws, not what the scope measures:
/// the scope's render stays sRGB.
#[test]
fn the_scope_measures_srgb_on_a_display_profile() {
    let mut h = edit_panel();
    h.request("engine.execute", json!({"command": "view.vectorscope", "params": {"show": true}}), T);
    h.settle(SETTLE);
    let srgb = h.app.renderer.scope_frame.as_ref().map(|f| f.image.clone()).expect("measured");
    let p3 =
        lightcraft_engine::display::Display::from_bytes("p3.icc", &lightcraft_codecs::icc::write_named(lightcraft_codecs::NamedSpace::DisplayP3))
            .unwrap_or_else(|e| panic!("a P3 profile: {e}"));
    h.app.renderer.set_display(Some(std::sync::Arc::new(p3)));
    // measured again for the new display (its render is asked for again)
    h.app.renderer.scope_frame = None;
    h.settle(SETTLE);
    let on_p3 = h.app.renderer.scope_frame.as_ref().map(|f| f.image.clone()).expect("measured again");
    assert_eq!(srgb.data, on_p3.data, "the same sRGB pixels");
}

/// The pointer over the photo picks the point it is on; over the panel, none.
#[test]
fn the_pointer_over_the_photo_picks_its_point() {
    let mut h = edit_panel();
    h.request("engine.execute", json!({"command": "view.vectorscope", "params": {"show": true}}), T);
    h.settle(SETTLE);
    let img = h.app.image_rect.expect("the photo is on screen");
    let canvas = h.app.canvas_rect.expect("the loupe is on screen");
    let shown = img.intersect(canvas);
    let at = shown.center();
    h.request("ui.move", json!({"x": at.x, "y": at.y}), T);
    h.step();
    let point = crate::panels::scopes::hovered_point(&h.app, &h.view.ctx).expect("a point on the photo");
    let expect = [(at.x - img.left()) / img.width(), (at.y - img.top()) / img.height()];
    assert!((point[0] - expect[0]).abs() < 1e-3 && (point[1] - expect[1]).abs() < 1e-3, "{point:?} vs {expect:?}");
    let scope = widget(&h, "vectorscope").expect("the vectorscope is on screen");
    h.request("ui.move", json!({"x": scope.center().x, "y": scope.center().y}), T);
    h.step();
    assert_eq!(crate::panels::scopes::hovered_point(&h.app, &h.view.ctx), None, "over the panel");
}

/// The pixel readout under the histogram: shown by default, it asks for no render until the
/// pointer is over the photo, then reads the colour there; its format follows `view.pixelValues`.
#[test]
fn the_pixel_readout_reads_the_point_under_the_pointer() {
    let mut h = edit_panel();
    assert!(widget(&h, "pixelValues").is_some(), "on by default");
    assert!(h.app.renderer.scope_frame.is_none() && !h.app.renderer.is_pending(Slot::Scopes), "no render before the pointer is on the photo");
    let img = h.app.image_rect.expect("the photo is on screen");
    let at = img.intersect(h.app.canvas_rect.expect("the loupe is on screen")).center();
    h.request("ui.move", json!({"x": at.x, "y": at.y}), T);
    h.settle(SETTLE);
    let id = h.app.session.active().expect("a photo");
    assert!(crate::panels::scopes::hovered_color(&h.app, &h.view.ctx, id).is_some(), "a color under the pointer");
    // the readout reads the frame's pixels only: with the vectorscope hidden, nothing measures it
    assert!(h.app.renderer.scope_measurements.is_empty() && !h.app.renderer.measuring_scopes(), "not measured while the scope is hidden");
    h.request("engine.execute", json!({"command": "view.vectorscope", "params": {"show": true}}), T);
    h.settle(SETTLE);
    assert!(!h.app.renderer.scope_measurements.is_empty(), "measured once the scope is shown");
    h.request("engine.execute", json!({"command": "view.vectorscope", "params": {"show": false}}), T);
    let r = h.request("engine.execute", json!({"command": "view.pixelValues", "params": {"format": "lab"}}), T);
    assert_eq!(r["result"]["format"], "lab", "{r}");
    assert!(h.app.ui.pixel_values, "choosing a format keeps the strip shown");
    let r = h.request("engine.execute", json!({"command": "view.pixelValues", "params": {"format": "cmyk"}}), T);
    assert_eq!(r["ok"], false, "an unknown format is refused: {r}");
    assert_eq!(h.app.ui.pixel_format, crate::state::PixelFormat::Lab);
    let r = h.request("engine.execute", json!({"command": "view.pixelValues", "params": {"show": "false", "format": "hsl"}}), T);
    assert_eq!(r["ok"], false, "a show that is not true or false is refused: {r}");
    assert!(h.app.ui.pixel_values && h.app.ui.pixel_format == crate::state::PixelFormat::Lab, "and changes nothing");
    h.request("engine.execute", json!({"command": "view.pixelValues"}), T);
    h.settle(SETTLE);
    assert!(widget(&h, "pixelValues").is_none(), "toggled off");
}

/// Its settings: each set by `view.vectorscope` leaves it shown, a bad value changes nothing, the skin
/// badge goes with the skin tone line, and the header's button opens the menu that sets them.
#[test]
fn the_settings_change_the_scope_and_nothing_else() {
    let mut h = edit_panel();
    h.request("engine.execute", json!({"command": "view.vectorscope", "params": {"show": true}}), T);
    h.settle(SETTLE);
    let r = h.request("engine.execute", json!({"command": "view.vectorscope", "params": {"skinTones": false, "zoom": 2, "extents": true}}), T);
    assert_eq!(r["result"]["show"], true, "a setting alone keeps it shown: {r}");
    assert_eq!(r["result"]["zoom"], 2, "{r}");
    h.settle(SETTLE);
    assert!(widget(&h, "vectorscope").is_some());
    assert!(widget(&h, "vectorscopeSkin").is_none(), "no badge without the skin tone line");
    let before = h.app.ui.vectorscope;
    for bad in [json!({"zoom": 3}), json!({"brightness": "max"}), json!({"color": "yes", "zoom": 4})] {
        let r = h.request("engine.execute", json!({"command": "view.vectorscope", "params": bad}), T);
        assert_eq!(r["ok"], false, "{bad} refused: {r}");
        assert_eq!(h.app.ui.vectorscope, before, "{bad} changed nothing");
    }
    assert_eq!(h.app.ui.scopes.front(), Some(crate::state::Scope::Vectorscope));
    // the colour targets' boxes say what they mark, and go with the targets
    h.request("engine.execute", json!({"command": "view.vectorscope", "params": {"zoom": 1}}), T);
    h.settle(SETTLE);
    assert!(widget(&h, "vectorscopeTarget:red").is_some(), "red's 75 % box is on the unzoomed plot");
    h.request("engine.execute", json!({"command": "view.vectorscope", "params": {"targets": false}}), T);
    h.settle(SETTLE);
    assert!(widget(&h, "vectorscopeTarget:red").is_none(), "no boxes without the targets");
    let r = h.request("ui.clickWidget", json!({"id": "button:vectorscopeSettings"}), T);
    assert_eq!(r["ok"], true, "the settings button is on screen: {r}");
    h.settle(SETTLE);
    let text = h.painted_text();
    assert!(
        ["Guides", "Skin Tone Line", "Saturation Rings", "Color Targets", "Extents", "Zoom", "Brightness"]
            .iter()
            .all(|w| text.iter().any(|t| t == w)),
        "the menu is open: {text:?}"
    );
}

/// An armed picker keeps the photo's drags while Select Area is open: no area is drawn under it.
#[test]
fn an_armed_tool_keeps_the_photo_while_select_area_is_open() {
    let mut h = edit_panel();
    let ask = |h: &mut Headless, method, params| {
        let reply = h.request(method, params, T);
        assert_eq!(reply["ok"], true, "{reply}");
        h.settle(SETTLE);
    };
    ask(&mut h, "engine.execute", json!({"command":"view.vectorscope","params":{"show":true,"selectArea":true}}));
    ask(&mut h, "engine.execute", json!({"command":"tool.wbPicker"}));
    assert_eq!(h.app.ui.tool, "wbPicker");
    let photo = h.app.image_rect.unwrap();
    let from = photo.center() + photo.size() * 0.25;
    let to = photo.center() - photo.size() * 0.25;
    ask(&mut h, "ui.drag", json!({"x":from.x,"y":from.y,"toX":to.x,"toY":to.y}));
    assert!(h.app.ui.scope_region.area.is_none(), "the drag was the tool's, not an area");
}

/// A rotate changes what the area's fractions cover, so the area is dropped rather than left on other pixels.
#[test]
fn rotating_the_photo_clears_the_selected_area() {
    let mut h = edit_panel();
    let ask = |h: &mut Headless, method, params| {
        let reply = h.request(method, params, T);
        assert_eq!(reply["ok"], true, "{reply}");
        h.settle(SETTLE);
    };
    ask(&mut h, "engine.execute", json!({"command":"view.vectorscope","params":{"show":true,"area":[0.0,0.0,0.25,0.5]}}));
    h.step();
    assert!(h.app.ui.scope_region.area.is_some(), "an unrelated frame keeps it");
    ask(&mut h, "engine.execute", json!({"command":"photo.rotateRight","params":{}}));
    h.step();
    assert!(h.app.ui.scope_region.area.is_none());
    ask(&mut h, "engine.execute", json!({"command":"view.vectorscope","params":{"area":[0.0,0.0,0.25,0.5]}}));
    h.step();
    assert!(h.app.ui.scope_region.area.is_some(), "an area given after the rotate is of the new frame");
}

/// `selectArea: true` where the controls would close at once is refused, not reported as open.
#[test]
fn select_area_is_refused_outside_the_edit_panel() {
    let mut h = edit_panel();
    let r = h.request("ui.set", json!({"right": "crop"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    for command in ["view.vectorscope", "view.waveform"] {
        let r = h.request("engine.execute", json!({"command":command,"params":{"show":true,"selectArea":true}}), T);
        assert_eq!(r["ok"], false, "{r}");
    }
    assert!(!h.app.ui.scope_region.selecting);
    assert!(h.app.ui.scopes.is_empty(), "a refused command changes nothing");
}
