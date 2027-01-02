//! The Color Mixer laid out as in Lightroom Classic (item 13 of the evening retest): "Mixer |
//! Point Color" tabs, Adjust HSL / Color, and in HSL the Hue | Saturation | Luminance | All groups
//! of eight colour sliders, each with its targeted adjustment. HSL is the default and the choice
//! is remembered; the sliders are the same `mixer.*` controls.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);
const BANDS: [&str; 8] = ["red", "orange", "yellow", "green", "aqua", "blue", "purple", "magenta"];

fn mixer() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1300.0, 2600.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    run(&mut h, "view.colorMixer", json!({}));
    h.settle(SETTLE);
    h
}

fn run(h: &mut Headless, command: &str, params: serde_json::Value) -> serde_json::Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    h.step();
    h.step();
    r["result"].clone()
}

fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.step();
    h.step();
}

fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

fn sliders(h: &Headless, part: &str) -> usize {
    BANDS.iter().filter(|b| has(h, &format!("slider:mixer.{b}.{part}"))).count()
}

#[test]
fn monochrome_tools_keep_white_balance_and_channel_mixing_and_preserve_colour_edits() {
    let mut h = mixer();
    h.view.ctx.enable_accesskit();
    run(&mut h, "develop.set", json!({"values":{"color.vibrance":31,"color.saturation":-17}}));
    let before = run(&mut h, "develop.get", json!({}));
    let both = |h: &Headless, shown: bool| {
        for slider in ["slider:color.vibrance", "slider:color.saturation"] {
            assert_eq!(has(h, slider), shown, "{slider}");
        }
    };
    both(&h, true);
    run(&mut h, "develop.treatment", json!({"bw":true}));
    h.settle(SETTLE);
    both(&h, false);
    assert!(has(&h, "slider:wb.temp") || has(&h, "slider:wb.tempRel"));
    assert!(h.app.widgets.iter().any(|(id, _)| id.starts_with("slider:bw.")));
    let advanced =
        |h: &Headless| h.view.accesskit.as_ref().unwrap().nodes.iter().find(|(_, n)| n.label() == Some("Advanced Mix")).unwrap().1.is_expanded();
    assert_eq!(advanced(&h), Some(false));
    click(&mut h, "flyout:bwConversion");
    h.settle(SETTLE);
    assert_eq!(advanced(&h), Some(true));
    both(&h, true);
    run(&mut h, "develop.treatment", json!({"bw":false}));
    h.settle(SETTLE);
    assert!(!has(&h, "flyout:bwConversion"));
    both(&h, true);
    assert_eq!(run(&mut h, "develop.get", json!({}))["color"], before["color"]);
}

#[test]
fn hsl_is_the_default_with_eight_sliders_per_group() {
    let mut h = mixer();
    for id in ["button:mixerTab-mixer", "button:mixerTab-point", "button:mixerAdjust-hsl", "button:mixerAdjust-color"] {
        assert!(has(&h, id), "{id}");
    }
    for g in ["hue", "sat", "lum", "all"] {
        assert!(has(&h, &format!("button:mixerGroup-{g}")), "{g}");
    }
    assert_eq!((h.app.ui.mixer_adjust.as_str(), h.app.ui.mixer_group.as_str()), ("hsl", "hue"), "HSL, Hue first");
    assert_eq!((sliders(&h, "hue"), sliders(&h, "sat"), sliders(&h, "lum")), (8, 0, 0), "eight Hue sliders");
    assert!(has(&h, "icon:tatMixer-hue"), "with its targeted adjustment");
    click(&mut h, "button:mixerGroup-sat");
    assert_eq!((sliders(&h, "hue"), sliders(&h, "sat"), sliders(&h, "lum")), (0, 8, 0));
    assert!(has(&h, "icon:tatMixer-sat"));
    click(&mut h, "button:mixerGroup-lum");
    assert_eq!((sliders(&h, "hue"), sliders(&h, "sat"), sliders(&h, "lum")), (0, 0, 8));
    // All: the three groups stacked, each with a heading and its targeted adjustment
    click(&mut h, "button:mixerGroup-all");
    assert_eq!((sliders(&h, "hue"), sliders(&h, "sat"), sliders(&h, "lum")), (8, 8, 8));
    let at = |h: &Headless, id: &str| h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| r.top()).unwrap_or_else(|| panic!("no {id}"));
    for g in ["hue", "sat", "lum"] {
        assert!(has(&h, &format!("mixerHeading:{g}")) && has(&h, &format!("icon:tatMixer-{g}")), "{g}");
    }
    assert!(at(&h, "mixerHeading:hue") < at(&h, "slider:mixer.red.hue"));
    assert!(at(&h, "slider:mixer.magenta.hue") < at(&h, "mixerHeading:sat"));
    assert!(at(&h, "slider:mixer.magenta.sat") < at(&h, "mixerHeading:lum"));
    // a group's targeted adjustment arms its tool
    click(&mut h, "icon:tatMixer-sat");
    assert_eq!(h.app.ui.tool, "tat:sat");
}

#[test]
fn the_sliders_are_the_mixer_controls() {
    let mut h = mixer();
    run(&mut h, "develop.set", json!({"control": "mixer.orange.hue", "value": -30}));
    let id = h.app.session.active().expect("a photo");
    assert_eq!(h.app.session.develop_of(id).expect("settings").mixer.orange.hue, -30.0);
    // the same value in Color mode, Orange
    run(&mut h, "view.colorMixer", json!({"adjust": "color", "band": "orange"}));
    h.settle(SETTLE);
    assert!(has(&h, "mixerBand:orange"), "the colour dots");
    assert_eq!((sliders(&h, "hue"), sliders(&h, "sat"), sliders(&h, "lum")), (1, 1, 1), "one colour's three sliders");
    assert!(has(&h, "slider:mixer.orange.hue"));
}

#[test]
fn the_choice_is_remembered_and_point_color_is_a_tab() {
    let mut h = mixer();
    click(&mut h, "button:mixerAdjust-color");
    assert_eq!(h.app.ui.mixer_adjust, "color");
    assert!(has(&h, "mixerBand:red"));
    // kept with the UI settings (a restart)
    let saved = serde_json::to_value(&h.app.ui).expect("ui state");
    let back: crate::UiState = serde_json::from_value(saved).expect("reads back");
    assert_eq!(back.mixer_adjust, "color");
    // older settings without it start in HSL
    let old: crate::UiState = serde_json::from_value(json!({})).expect("defaults");
    assert_eq!((old.mixer_tab.as_str(), old.mixer_adjust.as_str(), old.mixer_group.as_str()), ("mixer", "hsl", "hue"));
    // Point Color is the second tab
    click(&mut h, "button:mixerTab-point");
    assert!(has(&h, "icon:pointColorPicker"), "Point Color's eyedropper");
    assert_eq!(sliders(&h, "hue") + sliders(&h, "sat") + sliders(&h, "lum"), 0);
    // the command checks what it is given
    let r = h.request("engine.execute", json!({"command": "view.colorMixer", "params": {"group": "chroma"}}), T);
    assert_eq!(r["ok"], false, "{r}");
}

/// A Color Mixer targeted adjustment whose button the layout no longer shows is put down (it would
/// change a hidden group); the command leaves full-screen preview, where the mixer can't be seen.
#[test]
fn a_hidden_groups_targeted_adjustment_is_put_down_and_the_command_shows_the_mixer() {
    let mut h = mixer();
    click(&mut h, "icon:tatMixer-hue");
    assert_eq!(h.app.ui.tool, "tat:hue");
    click(&mut h, "button:mixerGroup-all");
    assert_eq!(h.app.ui.tool, "tat:hue", "All shows the Hue group's button too");
    click(&mut h, "button:mixerGroup-sat");
    assert_eq!(h.app.ui.tool, "", "Saturation hides Hue's");
    click(&mut h, "icon:tatMixer-sat");
    run(&mut h, "view.colorMixer", json!({"adjust": "color"}));
    assert_eq!(h.app.ui.tool, "tat:sat", "Color mode shows all three");
    run(&mut h, "view.colorMixer", json!({"tab": "point"}));
    assert_eq!(h.app.ui.tool, "", "Point Color shows none");
    h.app.ui.fullscreen = true;
    run(&mut h, "view.colorMixer", json!({"tab": "mixer"}));
    assert!(!h.app.ui.fullscreen);
}

#[test]
fn alt_alone_switches_the_point_range_during_one_uninterrupted_edit() {
    use egui::{Event, Modifiers, PointerButton};
    use lightcraft_pipeline::Overlay;

    let mut h = mixer();
    run(&mut h, "view.colorMixer", json!({"tab": "point"}));
    run(&mut h, "pointColor.pick", json!({"x": 0.3, "y": 0.5}));
    assert!(h.settle(SETTLE));
    let id = h.app.session.active().unwrap();
    let settings = |h: &Headless| h.app.session.develop_of(id).unwrap();
    let overlay = |h: &Headless| crate::panels::detail::view_overlay(&h.app, &settings(h));
    let before = settings(&h);
    let undo = h.app.session.undo.len();
    let from = crate::control::widget_rect(&h.app, "slider:pointColor.hueShift").expect("Hue Shift").center();
    let to = from + egui::vec2(30.0, 0.0);
    let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
    h.app.synthetic.extend([Event::PointerMoved(from), button(from, true), Event::PointerMoved(to)]);
    assert!(h.settle(SETTLE));
    let serial = h.app.session.interaction_serial().expect("a live Hue Shift drag");
    let during = settings(&h);
    assert_ne!(during.point_colors, before.point_colors);
    assert_eq!(overlay(&h), Overlay::None);
    let focus = |h: &Headless| {
        let ctx = &h.view.ctx;
        craft::ui::runtime::focus::focused_rec(ctx).map(|f| f.stop.id).or_else(|| ctx.memory(|m| m.focused()))
    };
    let owner = focus(&h);
    for (modifiers, expected) in [(Modifiers::ALT, Overlay::PointColorRange(0)), (Modifiers::NONE, Overlay::None)] {
        h.app.synthetic.push(Event::ModifiersChanged(modifiers));
        assert!(h.settle(SETTLE));
        assert_eq!(overlay(&h), expected);
        assert_eq!(focus(&h), owner);
        assert!(!h.app.ui.point_color_visualize);
        assert_eq!(h.app.session.interaction_serial(), Some(serial));
        assert_eq!(settings(&h), during);
        assert_eq!(h.app.session.undo.len(), undo);
    }
    h.app.synthetic.push(button(to, false));
    assert!(h.settle(SETTLE));
    assert_eq!(h.app.session.undo.len(), undo + 1);
    run(&mut h, "edit.undo", json!({}));
    assert_eq!(settings(&h), before);
    run(&mut h, "edit.redo", json!({}));
    assert_eq!(settings(&h), during);
}

/// A B&W photo's mixer shows its B&W mix: Point Color's range view can't stay on the photo.
#[test]
fn point_colors_range_view_is_off_for_a_bw_photo() {
    let mut h = mixer();
    run(&mut h, "view.colorMixer", json!({"tab": "point"}));
    h.app.ui.point_color_visualize = true;
    h.app.ui.point_color = 0;
    let id = h.app.session.active().expect("a photo");
    let mut d = (*h.app.session.develop_of(id).expect("settings")).clone();
    d.point_colors.push(Default::default());
    assert!(matches!(crate::panels::detail::view_overlay(&h.app, &d), lightcraft_pipeline::Overlay::PointColorRange(0)));
    d.treatment = lightcraft_develop::Treatment::Bw;
    assert!(!matches!(crate::panels::detail::view_overlay(&h.app, &d), lightcraft_pipeline::Overlay::PointColorRange(_)));
}

/// A B&W photo's mixer always shows its Luminance targeted adjustment: the command keeps it.
#[test]
fn a_bw_photos_luminance_targeted_adjustment_stays() {
    let mut h = mixer();
    run(&mut h, "develop.treatment", json!({"bw": true}));
    h.app.ui.tool = "tat:lum".into();
    run(&mut h, "view.colorMixer", json!({}));
    assert_eq!(h.app.ui.tool, "tat:lum");
    h.app.ui.tool = "tat:hue".into();
    run(&mut h, "view.colorMixer", json!({}));
    assert_eq!(h.app.ui.tool, "", "no Hue on a B&W photo");
}

/// Point Color's picker is put down when its tab is left, so a click on the photo picks no colour.
#[test]
fn point_colors_picker_is_put_down_when_its_tab_is_left() {
    let mut h = mixer();
    run(&mut h, "view.colorMixer", json!({"tab": "point"}));
    h.app.ui.tool = "pointColor".into();
    run(&mut h, "view.colorMixer", json!({}));
    assert_eq!(h.app.ui.tool, "pointColor", "still on its tab");
    run(&mut h, "view.colorMixer", json!({"tab": "mixer"}));
    assert_eq!(h.app.ui.tool, "", "the Mixer tab puts it down");
}

/// On a B&W photo the command says the layout shown, its B&W mix, not Point Color: the choice of
/// tab is kept for colour photos.
#[test]
fn a_bw_photo_reports_the_mixer_it_shows() {
    let mut h = mixer();
    run(&mut h, "develop.treatment", json!({"bw": true}));
    let r = run(&mut h, "view.colorMixer", json!({"tab": "point"}));
    assert_eq!(r["tab"], "mixer", "{r}");
    assert_eq!(h.app.ui.mixer_tab, "point", "kept for colour photos");
}

/// Opening the Color Mixer from Masking puts the Masking colour picker down, so a click on the photo is the Edit
/// panel's again, not a colour sample for a mask.
#[test]
fn the_color_mixer_command_puts_down_the_masking_picker() {
    let mut h = mixer();
    let r = h.request("ui.set", json!({"right": "masking"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.tool = "colorRange".into();
    run(&mut h, "view.colorMixer", json!({}));
    assert_eq!(h.app.ui.tool, "", "the Masking picker is put down");
    // the White Balance picker is the Edit panel's own, and stays
    let r = h.request("ui.set", json!({"right": "masking"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.tool = "wbPicker".into();
    run(&mut h, "view.colorMixer", json!({}));
    assert_eq!(h.app.ui.tool, "wbPicker");
}

/// A photo turned B&W while Point Color's picker is out puts the picker down when the panel next shows its B&W
/// mix, so a click on the photo picks no colour.
#[test]
fn point_colors_picker_is_put_down_when_the_photo_turns_bw() {
    let mut h = mixer();
    run(&mut h, "view.colorMixer", json!({"tab": "point"}));
    h.app.ui.tool = "pointColor".into();
    run(&mut h, "develop.treatment", json!({"bw": true}));
    h.settle(SETTLE);
    assert_eq!(h.app.ui.tool, "", "no Point Color on a B&W photo");
}

/// Another panel's targeted adjustment (Curve's) is put down too when the Color Mixer opens from Masking: only the
/// mixer's own tools stay.
#[test]
fn the_color_mixer_command_puts_down_the_curves_targeted_adjustment() {
    let mut h = mixer();
    let r = h.request("ui.set", json!({"right": "masking"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.tool = "tat:curve".into();
    run(&mut h, "view.colorMixer", json!({}));
    assert_eq!(h.app.ui.tool, "");
}

/// The band the command reports is the one the panel shows: a remembered value from before the bands ("hue")
/// shows Red, and the reply can be fed back.
#[test]
fn the_color_mixer_reports_the_band_it_shows() {
    let mut h = mixer();
    h.app.ui.mixer_mode = "hue".into();
    let r = run(&mut h, "view.colorMixer", json!({}));
    assert_eq!(r["band"], "red", "{r}");
    run(&mut h, "view.colorMixer", json!({"band": r["band"]}));
}

/// Each HSL slider sets its own band's own adjustment: a drag on a representative band of each group moves that
/// control and no other.
#[test]
fn an_hsl_slider_drag_sets_its_bands_control() {
    let mut h = mixer();
    run(&mut h, "view.colorMixer", json!({"adjust": "hsl", "group": "all"}));
    h.settle(SETTLE);
    let mut moved: Vec<String> = Vec::new();
    for (band, part) in [("red", "hue"), ("blue", "sat"), ("green", "lum")] {
        let ctl = format!("mixer.{band}.{part}");
        let r = h.request("ui.dragWidget", json!({"id": format!("slider:{ctl}"), "fx": 0.5, "fy": 0.5, "dx": 40.0, "dy": 0.0, "steps": 8}), T);
        assert_eq!(r["ok"], true, "{ctl}: {r}");
        h.settle(SETTLE);
        moved.push(ctl.clone());
        let id = h.app.session.active().expect("a photo");
        let d = h.app.session.develop_of(id).expect("settings");
        for b in BANDS {
            for p in ["hue", "sat", "lum"] {
                let other = format!("mixer.{b}.{p}");
                let v = lightcraft_develop::controls::get(&d, &other).unwrap_or(0.0);
                if moved.contains(&other) {
                    assert!(v > 0.0, "{other} moves with its own slider: {v}");
                } else {
                    assert_eq!(v, 0.0, "{other} stays when {ctl} is dragged");
                }
            }
        }
    }
}

/// In Solo Mode the Color Mixer command closes the Light section and its Curve, so the Curve's targeted adjustment
/// is put down; without Solo Mode the Curve stays on screen and keeps it.
#[test]
fn solo_mode_puts_down_the_curves_targeted_adjustment() {
    let mut h = mixer();
    // (the Curve on screen: Light open with its Curve flyout, its targeted adjustment picked up)
    if !h.app.ui.flyout_open("curve") {
        h.app.ui.toggle_flyout("curve");
    }
    h.app.ui.tool = "tat:curve".into();
    run(&mut h, "view.colorMixer", json!({}));
    assert!(h.app.ui.section_open("light") && h.app.ui.flyout_open("curve"), "the Curve is still shown");
    assert_eq!(h.app.ui.tool, "tat:curve", "and keeps its targeted adjustment");
    // Solo Mode from Light alone: the command opens Color and closes Light
    h.app.ui.single_panel = true;
    h.app.ui.open_sections = vec!["light".into()];
    run(&mut h, "view.colorMixer", json!({}));
    assert_eq!(h.app.ui.open_sections, ["color"], "Solo Mode closes Light");
    assert_eq!(h.app.ui.tool, "", "Solo Mode hides the Curve");
}
