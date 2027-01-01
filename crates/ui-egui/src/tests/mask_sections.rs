//! Headless tests of the Masking panel's section headers and their eyes (`mask.sectionEnabled`).

use std::time::Duration;

use lightcraft_develop::{LocalAdjustments, Mask};
use serde_json::json;

use crate::headless::Headless;
use crate::panels::masking::{LOCAL, local_section};
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

/// Detail view, Masking panel, a radial mask selected.
fn mask_panel() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 3600.0], 1.0);
    assert_eq!(h.request("ui.set", json!({"view": "detail"}), T)["ok"], true);
    exec(&mut h, "panel.masking", json!({}));
    exec(&mut h, "mask.add", json!({"kind": "radial"}));
    h.step();
    h.step();
    h
}

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
}

fn widgets(h: &mut Headless) -> String {
    h.request("ui.widgets", json!({}), T).to_string()
}

fn mask(h: &Headless) -> Mask {
    let id = h.app.session.active().expect("active photo");
    let d = h.app.session.develop_of(id).unwrap_or_default();
    d.masks.iter().find(|m| Some(m.id) == h.app.session.active_mask).cloned().expect("a selected mask")
}

/// The panel's foldable groups, with the engine section each one's eye switches.
const GROUPS: [(&str, &str); 7] = [
    ("maskLight", "tone"),
    ("maskColor", "color"),
    ("maskEffectsGroup", "effects"),
    ("maskDetail", "detail"),
    ("maskPointColor", "pointColor"),
    ("maskCurve", "curve"),
    ("maskGrading", "grading"),
];

/// Opens the groups of sliders, as a user does by clicking their headers (Light is open at first).
fn open_slider_groups(h: &mut Headless) {
    for (group, _) in &GROUPS[..4] {
        if !h.app.ui.mask_group_open(group) {
            h.app.ui.toggle_mask_group(group);
        }
    }
    h.step();
    h.step();
}

fn click_eye(h: &mut Headless, section: &str) {
    let (group, _) = GROUPS.iter().find(|(_, s)| *s == section).expect("a section with a header");
    assert_eq!(h.request("ui.hoverWidget", json!({"id": format!("section:{group}")}), T)["ok"], true, "{section}");
    let r = h.request("ui.clickWidget", json!({"id": format!("sectionEye:{group}")}), T);
    assert_eq!(r["ok"], true, "{section}: {r}");
    h.step();
}

#[test]
fn every_local_slider_sits_under_the_header_of_its_engine_section() {
    for s in LOCAL {
        if s.id == "lens_blur" {
            // Lens Blur has its own block and eye (`lens_blur_off`): no engine section switches it
            assert_eq!(local_section(s.id), None);
            let adjust: LocalAdjustments = serde_json::from_value(json!({ "lens_blur": 10.0 })).unwrap();
            for other in Mask::SECTIONS {
                let mut m = Mask { adjust, ..Mask::default() };
                m.set_section_enabled(other, false);
                assert_eq!(m.effective().adjust.lens_blur, 10.0, "section {other} off must leave Lens Blur to its own eye");
            }
            continue;
        }
        let section = local_section(s.id).unwrap_or_else(|| panic!("slider {} is under no section header", s.id));
        assert!(Mask::SECTIONS.contains(&section), "{}: {section} is not an engine section", s.id);
        // the engine agrees: switching that section off neutralises the slider, switching any other leaves it alone
        let adjust: LocalAdjustments = serde_json::from_value(json!({ s.id: 10.0 })).unwrap();
        for other in Mask::SECTIONS {
            let mut m = Mask { adjust, ..Mask::default() };
            m.set_section_enabled(other, false);
            let kept = crate::panels::masking::local_get(&m.effective().adjust, s.id);
            assert_eq!(kept == 0.0, other == section, "{}: section {other} off leaves {kept} (belongs to {section})", s.id);
        }
    }
}

#[test]
fn the_selected_mask_shows_a_header_with_an_eye_per_section() {
    let mut h = mask_panel();
    open_slider_groups(&mut h);
    let all = widgets(&mut h);
    for (id, _) in GROUPS {
        assert!(all.contains(&format!("section:{id}")), "header {id}: {all}");
    }
    // every slider stays shown with the section on
    for s in LOCAL {
        assert!(all.contains(&format!("slider:{}", s.id)), "slider {}: {all}", s.id);
    }
}

/// A mask's own Point Color is a setting, as its sliders are: with a sample the mask shows its effect, not its
/// overlay, and so it does while its section eye is switched (`panels::detail::overlay_mask` has the rule).
#[test]
fn a_mask_with_only_a_point_color_sample_shows_its_effect_not_its_overlay() {
    use crate::panels::detail::{overlay_mask, view_overlay};
    use lightcraft_pipeline::Overlay;
    let mut h = mask_panel();
    let d = |h: &Headless| (*h.app.session.develop_of(h.app.session.active().unwrap()).unwrap()).clone();
    assert!(overlay_mask(&h.app, &d(&h)).is_some(), "a mask without settings shows what it selects");
    exec(&mut h, "mask.pointColor.pick", json!({"x": 0.5, "y": 0.5}));
    assert_eq!(mask(&h).point_colors.len(), 1);
    (h.app.ui.mask_hover, h.app.ui.mask_hover_prev) = (None, None);
    assert_eq!(view_overlay(&h.app, &d(&h)), Overlay::None);
    for _ in 0..2 {
        click_eye(&mut h, "pointColor");
        (h.app.ui.mask_hover, h.app.ui.mask_hover_prev) = (None, None);
        assert_eq!(view_overlay(&h.app, &d(&h)), Overlay::None);
    }
}

#[test]
fn a_header_eye_toggles_that_masks_section_in_one_undo_step() {
    let mut h = mask_panel();
    exec(&mut h, "mask.adjust", json!({"values": {"exposure": 1.0}}));
    h.step();
    for section in ["tone", "curve", "color", "effects", "detail", "pointColor", "grading"] {
        let before = h.app.session.undo.len();
        click_eye(&mut h, section);
        assert!(!mask(&h).section_enabled(section), "{section} is off");
        assert_eq!(mask(&h).disabled_sections, vec![section.to_string()], "only that section");
        assert_eq!(h.app.session.undo.len(), before + 1, "{section}: one undo step");
        click_eye(&mut h, section);
        assert!(mask(&h).section_enabled(section), "{section} is on again");
        assert_eq!(h.app.session.undo.len(), before + 2);
    }
    // an off section keeps its sliders, editable, and its values
    click_eye(&mut h, "tone");
    h.step();
    assert!(widgets(&mut h).contains("slider:exposure"), "the slider stays");
    assert_eq!(mask(&h).adjust.exposure, 1.0, "its value is kept");
    let r = h.request("ui.clickWidget", json!({"id": "slider:exposure", "fx": 0.8}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(mask(&h).adjust.exposure > 1.0, "still editable: {}", mask(&h).adjust.exposure);
}

#[test]
fn a_keyboard_user_can_bypass_mask_grading_without_hovering() {
    use egui::accesskit::Toggled;

    let mut h = mask_panel();
    h.view.ctx.enable_accesskit();
    exec(&mut h, "mask.grading.set", json!({"values": {"grading.midtones.hue": 30, "grading.midtones.sat": 50}}));
    let grade = mask(&h).grading;
    h.events.push(egui::Event::PointerGone);
    h.step();
    let eye = h.app.widget_hits.iter().find(|(name, _)| *name == "sectionEye:maskGrading").map(|(_, hit)| hit.id).expect("grading bypass");
    let key = |h: &mut Headless, key| {
        assert_eq!(h.request("ui.key", json!({"key": key}), T)["ok"], true);
        h.step();
    };
    let focused = |h: &Headless| craft::ui::runtime::focus::focused_rec(&h.view.ctx).map(|focus| focus.stop.id);
    for _ in 0..200 {
        if focused(&h) == Some(eye) {
            break;
        }
        key(&mut h, "Tab");
    }
    assert_eq!(focused(&h), Some(eye));
    let toggled = |h: &Headless| {
        let tree = h.view.accesskit.as_ref().expect("accessibility tree");
        let (_, node) = tree.nodes.iter().find(|(id, _)| *id == eye.accesskit_id()).expect("grading bypass node");
        assert!(node.label().is_some_and(|label| label.starts_with(crate::i18n::tr("Color Grading"))));
        node.toggled()
    };
    assert_eq!(toggled(&h), Some(Toggled::True));
    let undo = h.app.session.undo.len();
    key(&mut h, "Space");
    assert!(!mask(&h).section_enabled("grading"));
    assert_eq!(mask(&h).grading, grade);
    assert_eq!(h.app.session.undo.len(), undo + 1);
    assert_eq!(toggled(&h), Some(Toggled::False));
    assert!(!h.app.ui.mask_group_open("maskGrading"));
    exec(&mut h, "edit.undo", json!({}));
    h.step();
    assert!(mask(&h).section_enabled("grading"));
    assert_eq!(mask(&h).grading, grade);
    assert_eq!(toggled(&h), Some(Toggled::True));
}

#[test]
fn a_focused_mask_wheel_edits_its_grade_and_announces_its_value() {
    let mut h = mask_panel();
    h.view.ctx.enable_accesskit();
    h.app.ui.toggle_mask_group("maskGrading");
    exec(&mut h, "mask.grading.set", json!({"values": {"grading.midtones.hue": 30, "grading.midtones.sat": 50}}));
    h.step();
    h.step();
    let wheel = h.app.widget_hits.iter().find(|(name, _)| *name == "maskGradingWheel").map(|(_, hit)| hit.id).expect("mask wheel");
    let focused = |h: &Headless| craft::ui::runtime::focus::focused_rec(&h.view.ctx).map(|focus| focus.stop.id);
    let key = |h: &mut Headless, key| {
        assert_eq!(h.request("ui.key", json!({"key": key}), T)["ok"], true);
        h.step();
    };
    for _ in 0..200 {
        if focused(&h) == Some(wheel) {
            break;
        }
        key(&mut h, "Tab");
    }
    assert_eq!(focused(&h), Some(wheel));
    let before = h.app.session.undo.len();
    key(&mut h, "ArrowRight");
    assert_eq!(focused(&h), Some(wheel));
    assert_eq!(mask(&h).grading.midtones.hue, 31.0);
    assert_eq!(h.app.session.undo.len(), before + 1);
    let tree = h.view.accesskit.as_ref().expect("accessibility tree");
    let (_, node) = tree.nodes.iter().find(|(id, _)| *id == wheel.accesskit_id()).expect("mask wheel's node");
    assert!(node.value().is_some_and(|value| value.contains("31") && value.contains("50")));
    let all = widgets(&mut h);
    for id in ["grading.midtones.hue", "grading.midtones.sat", "grading.midtones.lum", "grading.blending", "grading.balance"] {
        assert!(all.contains(&format!("sliderField:maskLocal:{id}")), "typed value for {id}");
    }
}

#[test]
fn escaping_a_mask_wheel_drag_restores_the_grade_without_an_undo_step() {
    let mut h = mask_panel();
    h.app.ui.toggle_mask_group("maskGrading");
    h.step();
    h.step();
    let before = mask(&h).grading;
    let undo = h.app.session.undo.len();
    let wheel = crate::control::widget_rect(&h.app, "maskGradingWheel").expect("mask wheel");
    let start = wheel.center();
    h.events.push(egui::Event::PointerMoved(start));
    h.step();
    h.events.push(egui::Event::PointerButton { pos: start, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
    h.step();
    for fraction in [0.125, 0.25] {
        h.events.push(egui::Event::PointerMoved(start + egui::vec2(wheel.width() * fraction, 0.0)));
        h.step();
    }
    assert_ne!(mask(&h).grading, before);
    assert!(h.app.session.interaction.is_some());
    assert_eq!(h.request("ui.key", json!({"key": "Escape"}), T)["ok"], true);
    h.step();
    assert!(h.app.session.interaction.is_none());
    assert_eq!(mask(&h).grading, before);
    assert_eq!(h.app.session.undo.len(), undo);
}
