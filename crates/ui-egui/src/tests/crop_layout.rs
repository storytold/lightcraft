//! Headless tests of the Crop panel's layout: every control is inside the panel, in every language and at the narrowest
//! width, none sits on another, the rows that belong together share a line, the fold hides and shows the manual
//! adjustments, and each control still answers to the name automation knows it by.

use std::time::Duration;

use egui::Rect;
use serde_json::json;

use crate::headless::Headless;
use crate::i18n::Locale;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);
const WINDOW: f32 = 1200.0;

/// The Crop panel of the first photo at `width`, in `locale`, tall enough to show all of it.
fn panel(width: f32, locale: Locale) -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [WINDOW, 2400.0], 1.0);
    let id = h.app.session.visible_cloned()[0];
    for (method, params) in [
        ("ui.set", json!({"view": "detail", "rightWidth": width, "language": locale.code()})),
        ("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0], "active": id.0}})),
        ("engine.execute", json!({"command": "panel.crop"})),
    ] {
        let r = h.request(method, params, T);
        assert_eq!(r["ok"], true, "{r}");
    }
    h.settle(SETTLE);
    h
}

fn rect(h: &Headless, name: &str) -> Option<Rect> {
    h.app.widgets.iter().rev().find(|(w, _)| w == name).map(|(_, r)| *r)
}

fn has(h: &Headless, name: &str) -> bool {
    rect(h, name).is_some()
}

fn click(h: &mut Headless, name: &str) {
    let r = h.request("ui.clickWidget", json!({"id": name}), T);
    assert_eq!(r["ok"], true, "{name}: {r}");
    h.settle(SETTLE);
}

/// Opens the menu `id` and picks its item `key`.
fn pick(h: &mut Headless, id: &str, key: &str) {
    click(h, &format!("dropdown:{id}"));
    click(h, &format!("{id}:{key}"));
}

fn execute(h: &mut Headless, command: &str, params: serde_json::Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    h.settle(SETTLE);
}

const MANUAL: [&str; 8] = [
    "slider:geometry.vertical",
    "slider:geometry.horizontal",
    "slider:geometry.rotate",
    "slider:geometry.shear",
    "slider:geometry.aspect",
    "slider:geometry.scale",
    "slider:geometry.offsetX",
    "slider:geometry.offsetY",
];

/// Every control of the panel in the state of the test below (a Spiral overlay, Guided perspective with a guide, the
/// manual adjustments open).
const EVERYTHING: [&str; 22] = [
    "button:cropReset",
    "dropdown:cropAspect",
    "cropSize",
    "button:cropLock",
    "button:cropSwapAspect",
    "slider:crop.angle",
    "cropAngleField",
    "button:straightenTool",
    "button:straightenAuto",
    "button:cropRotateLeft",
    "button:cropRotateRight",
    "button:cropFlipH",
    "button:cropFlipV",
    "dropdown:cropOverlay",
    "button:cropOverlayOrient",
    "button:cropStyle-lightroom",
    "button:cropStyle-photoshop",
    "dropdown:upright",
    "button:uprightDraw",
    "button:uprightClear",
    "slider:geometry.strength",
    "check:crop.constrain",
];

/// The panel with everything that takes room showing.
fn full(width: f32, locale: Locale) -> Headless {
    let mut h = panel(width, locale);
    pick(&mut h, "cropOverlay", "spiral");
    execute(&mut h, "tool.guidedUpright", json!({}));
    execute(&mut h, "geometry.guides", json!({"guides": [[0.2, 0.3, 0.8, 0.3]]}));
    click(&mut h, "section:cropManual");
    h
}

/// In every language, at the narrowest panel and the default one, every control is inside the panel and none is on
/// another.
#[test]
fn every_crop_control_is_inside_the_panel_and_clear_of_the_others() {
    use crate::state::RIGHT_WIDTH;
    for width in [RIGHT_WIDTH.min, RIGHT_WIDTH.default] {
        for locale in [Locale::En, Locale::De, Locale::Fi, Locale::Ru] {
            let h = full(width, locale);
            let canvas = h.app.canvas_rect.expect("the canvas");
            let at = format!("{locale:?} at {width}");
            let names: Vec<&str> = EVERYTHING.iter().chain(MANUAL.iter()).chain(["section:cropManual"].iter()).copied().collect();
            let mut placed = Vec::new();
            for name in names {
                let r = rect(&h, name).unwrap_or_else(|| panic!("{at}: no {name}"));
                assert!(r.left() >= canvas.right() - 1.0 && r.right() <= WINDOW + 0.5, "{at}: {name} {r:?} is outside the panel");
                assert!(r.width() <= width + 0.5, "{at}: {name} {r:?} is wider than the panel");
                placed.push((name, r));
            }
            for (i, (a, ra)) in placed.iter().enumerate() {
                for (b, rb) in &placed[i + 1..] {
                    // the angle's value is the top line of its own slider row
                    if matches!((*a, *b), ("slider:crop.angle", "cropAngleField")) {
                        continue;
                    }
                    assert!(!ra.shrink(0.5).intersects(rb.shrink(0.5)), "{at}: {a} {ra:?} is on {b} {rb:?}");
                }
            }
        }
    }
}

/// The ratio menu, the padlock and the swap button are one row, and the menu and the Perspective menu fill the row the
/// buttons above them fill. The size that follows the crop never moves the row.
#[test]
fn the_ratio_menu_and_its_buttons_share_a_row() {
    let mut h = panel(crate::state::RIGHT_WIDTH.default, Locale::En);
    let (menu, lock, swap) = ("dropdown:cropAspect", "button:cropLock", "button:cropSwapAspect");
    let (menu, lock, swap) = (rect(&h, menu).expect("menu"), rect(&h, lock).expect("lock"), rect(&h, swap).expect("swap"));
    assert!(menu.y_range().contains(lock.center().y) && menu.y_range().contains(swap.center().y), "one row: {menu:?} {lock:?} {swap:?}");
    assert!(menu.right() <= lock.left() && lock.right() <= swap.left(), "menu, then lock, then swap");
    let upright = rect(&h, "dropdown:upright").expect("the Perspective Correction menu");
    let flip = rect(&h, "button:cropFlipV").expect("the last of the turn and flip buttons");
    assert!((upright.right() - flip.right()).abs() < 1.0, "full width: {upright:?} against {flip:?}");
    assert!((swap.right() - flip.right()).abs() < 1.0, "the row ends where the buttons' row does");
    // a smaller crop writes a different size; the rows do not move
    let rows = |h: &Headless| ["dropdown:cropAspect", "slider:crop.angle", "button:cropRotateLeft"].map(|name| rect(h, name).expect(name).top());
    let before = rows(&h);
    execute(&mut h, "crop.set", json!({"rect": [0.1, 0.1, 0.8, 0.9]}));
    assert_eq!(rows(&h), before, "the crop's size changed, the layout did not");
}

/// Manual Adjustments starts shut; one click opens the sliders, the next hides them.
#[test]
fn the_manual_adjustments_fold_shows_and_hides_the_sliders() {
    let mut h = panel(crate::state::RIGHT_WIDTH.default, Locale::En);
    assert!(has(&h, "section:cropManual"));
    assert!(MANUAL.iter().all(|name| !has(&h, name)), "shut at first");
    assert!(!h.app.ui.crop_manual_open);
    click(&mut h, "section:cropManual");
    assert!(h.app.ui.crop_manual_open, "one click opens it");
    assert!(MANUAL.iter().all(|name| has(&h, name)), "all of them show");
    click(&mut h, "section:cropManual");
    assert!(!h.app.ui.crop_manual_open, "one click shuts it");
    assert!(MANUAL.iter().all(|name| !has(&h, name)));
}

fn hold_slider_drag(h: &mut Headless, control: &str) {
    let start = rect(h, &format!("sliderThumb:{control}")).expect("slider thumb").center();
    h.events.extend([
        egui::Event::PointerMoved(start),
        egui::Event::PointerButton { pos: start, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE },
    ]);
    h.step();
    h.events.push(egui::Event::PointerMoved(start + egui::vec2(30.0, 0.0)));
    h.step();
    assert_eq!(h.app.ui.dragging_control.as_deref(), Some(control));
    assert!(h.app.session.interaction.is_some(), "the pointer is still held");
}

#[test]
fn closing_manual_adjustments_commits_its_live_drag() {
    for close_through_control in [true, false] {
        let mut h = panel(crate::state::RIGHT_WIDTH.default, Locale::En);
        h.view.ctx.enable_accesskit();
        click(&mut h, "section:cropManual");
        let id = h.app.session.active().expect("the photo");
        let vertical = |h: &Headless| h.app.session.develop_of(id).unwrap_or_default().geometry.vertical;
        let (before, undo) = (vertical(&h), h.app.session.undo.len());
        hold_slider_drag(&mut h, "geometry.vertical");
        let live = vertical(&h);
        assert_ne!(live, before, "the drag changed the photo");
        if close_through_control {
            let r = h.request("ui.set", json!({"cropManualOpen": false}), T);
            assert_eq!(r["ok"], true, "{r}");
        } else {
            // Activate the disclosure while the pointer still belongs to the slider.
            let (_, hit) = h.app.widget_hits.iter().rev().find(|(name, _)| name == "section:cropManual").expect("the disclosure");
            h.events.push(egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                action: egui::accesskit::Action::Click,
                target_tree: egui::accesskit::TreeId::ROOT,
                target_node: hit.id.accesskit_id(),
                data: None,
            }));
            h.step();
        }
        assert!(!h.app.ui.crop_manual_open);
        assert!(h.app.ui.dragging_control.is_none() && h.app.session.interaction.is_none());
        assert_eq!(vertical(&h), live);
        assert_eq!(h.app.session.undo.len(), undo + 1);
    }
}

#[test]
fn closing_manual_adjustments_keeps_straighten_dragging() {
    let mut h = panel(crate::state::RIGHT_WIDTH.default, Locale::En);
    click(&mut h, "section:cropManual");
    hold_slider_drag(&mut h, "crop.angle");
    let interaction = h.app.session.interaction_serial();
    let r = h.request("ui.set", json!({"cropManualOpen": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(!h.app.ui.crop_manual_open);
    assert_eq!(h.app.session.interaction_serial(), interaction);
    assert_eq!(h.app.ui.dragging_control.as_deref(), Some("crop.angle"));
}

#[test]
fn a_straighten_draft_cannot_edit_the_next_photo() {
    let mut h = panel(crate::state::RIGHT_WIDTH.default, Locale::En);
    let first = h.app.session.active().expect("the first photo");
    let next = h.app.session.visible_cloned().into_iter().find(|id| *id != first).expect("another photo");
    click(&mut h, "cropAngleField");
    for (method, params) in [("ui.key", json!({"key": "a", "cmd": true})), ("ui.text", json!({"text": "12"}))] {
        let r = h.request(method, params, T);
        assert_eq!(r["ok"], true, "{r}");
    }
    assert!(has(&h, "sliderField:crop.angle"), "the first photo has a draft");
    execute(&mut h, "library.select", json!({"ids": [next.0], "active": next.0}));
    assert!(has(&h, "cropAngleField"), "the second photo has a Straighten value");
    assert!(!has(&h, "sliderField:crop.angle"), "the first photo's editor did not carry over");
    let r = h.request("ui.key", json!({"key": "Enter"}), T);
    assert_eq!(r["ok"], true, "{r}");
    for id in [first, next] {
        assert_eq!(h.app.session.develop_of(id).unwrap_or_default().crop.geometry.angle, 0.0);
    }
}

/// The Changed dot is there, shut or open, once a manual adjustment is off its default, and not before.
#[test]
fn a_dot_says_a_manual_adjustment_is_changed() {
    let mut h = panel(crate::state::RIGHT_WIDTH.default, Locale::En);
    assert!(!has(&h, "cropManualChanged"));
    execute(&mut h, "develop.set", json!({"control": "geometry.vertical", "value": -18.0}));
    assert!(has(&h, "cropManualChanged"), "shut");
    click(&mut h, "section:cropManual");
    assert!(has(&h, "cropManualChanged"), "open");
    execute(&mut h, "develop.set", json!({"control": "geometry.vertical", "value": 0.0}));
    assert!(!has(&h, "cropManualChanged"), "back at its default");
}

/// Correction Strength is there only while a Perspective Correction mode is on.
#[test]
fn the_correction_strength_shows_while_a_mode_is_on() {
    let mut h = panel(crate::state::RIGHT_WIDTH.default, Locale::En);
    let strength = "slider:geometry.strength";
    assert!(!has(&h, strength), "off at first");
    execute(&mut h, "geometry.upright", json!({"mode": "guided"}));
    assert!(has(&h, strength));
    execute(&mut h, "geometry.upright", json!({"mode": "off"}));
    assert!(!has(&h, strength));
}

/// Each control keeps the name automation knows it by, in some state of the panel.
#[test]
fn every_crop_control_keeps_its_automation_name() {
    let h = full(crate::state::RIGHT_WIDTH.default, Locale::En);
    for name in EVERYTHING.iter().chain(MANUAL.iter()) {
        assert!(has(&h, name), "no {name}");
    }
    let mut h = panel(crate::state::RIGHT_WIDTH.default, Locale::En);
    pick(&mut h, "upright", "auto");
    assert!(has(&h, "button:uprightUpdate"), "Update shows beside Auto");
    assert_eq!(rect(&h, "sliderValue:crop.angle"), rect(&h, "cropAngleField"), "one value, both names");
}

/// The turn and flip buttons run their commands once per click.
#[test]
fn the_turn_and_flip_buttons_run_once() {
    let mut h = panel(crate::state::RIGHT_WIDTH.default, Locale::En);
    let id = h.app.session.active().expect("a photo");
    let develop = |h: &Headless| h.app.session.develop_of(id).unwrap_or_default();
    let before = develop(&h);
    click(&mut h, "button:cropFlipH");
    assert_ne!(develop(&h).crop.flip_h, before.crop.flip_h, "one click flips once");
    click(&mut h, "button:cropFlipV");
    assert_ne!(develop(&h).crop.flip_v, before.crop.flip_v);
    let journal = h.app.session.journal.len();
    click(&mut h, "button:cropRotateLeft");
    assert_eq!(h.app.session.journal.len(), journal + 1, "one command per click");
    assert_ne!(develop(&h).orientation, before.orientation);
    click(&mut h, "button:cropRotateRight");
    assert_eq!(develop(&h).orientation, before.orientation, "right undoes left");
}
