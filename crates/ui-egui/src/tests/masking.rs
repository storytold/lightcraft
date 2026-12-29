//! Headless tests of the Masking and Remove tools on the photo: overlay keys, pins, spot editing.

use std::time::Duration;

use lightcraft_develop::MaskShape;
use serde_json::json;

use crate::headless::Headless;
use crate::state::RightPanel;
use crate::tests_fixtures::SyntheticLibrary;
use crate::{LightcraftApp, Services};
use lightcraft_catalog::Rule;

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);
/// Pointer requests play out one frame per event, so a long gesture can outlast `T` in slow (instrumented) builds.
const INPUT: Duration = Duration::from_secs(120);

fn detail(panel: &str) -> Headless {
    let services = Services { png: None, ..Default::default() };
    detail_with_app(LightcraftApp::new(lightcraft_engine::Session::with_demo(), services), panel)
}

fn detail_with_app(app: LightcraftApp, panel: &str) -> Headless {
    detail_sized(app, panel, [1200.0, 800.0])
}

fn detail_sized(app: LightcraftApp, panel: &str, size: [f32; 2]) -> Headless {
    let mut h = Headless::new(app, size, 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("engine.execute", json!({"command": panel}), T);
    assert_eq!(r["ok"], true, "{r}");
    h
}

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) -> serde_json::Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    r["result"].clone()
}

fn pointer(h: &mut Headless, events: serde_json::Value) {
    let r = h.request("ui.pointer", json!({"events": events}), INPUT);
    assert_eq!(r["ok"], true, "{r}");
}

fn develop(h: &Headless) -> lightcraft_develop::DevelopSettings {
    let id = h.app.session.active().expect("active photo");
    (*h.app.session.develop_of(id).unwrap_or_default()).clone()
}

fn click(h: &mut Headless, id: &str) {
    // a photo with masks shows the tiles of a new mask once New Mask is open
    let on_screen = |h: &Headless, id: &str| h.app.widgets.iter().any(|(w, _)| w == id);
    if id.starts_with("maskNew:") && !on_screen(h, id) && on_screen(h, "button:maskNewToggle") {
        let r = h.request("ui.clickWidget", json!({"id": "button:maskNewToggle"}), T);
        assert_eq!(r["ok"], true, "button:maskNewToggle: {r}");
    }
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
}

#[test]
fn mask_effects_eye_previews_only_global_edits_and_restores_each_masks_visibility() {
    // Use a file that fits at native size, so both renders start from the same decoded pixels.
    let library = SyntheticLibrary::with_dimensions("mask-effects-eye", 1, [384, 256]);
    let mut h = detail_with_app(library.app(), "panel.masking");
    h.app.renderer.keep_pixels = true;
    h.view.ctx.enable_accesskit();
    let cmd = "view.maskEffects";
    assert!(h.app.run(cmd, json!({})).is_err(), "empty list has no effect to hide");
    exec(&mut h, "develop.set", json!({"values": {"light.exposure": 1.0}}));
    exec(&mut h, "mask.add", json!({"kind": "radial"}));
    let first = h.app.session.active_mask.unwrap();
    exec(&mut h, "mask.visible", json!({"id": first}));
    exec(&mut h, "mask.add", json!({"kind": "linear"}));
    exec(&mut h, "mask.adjust", json!({"values": {"exposure": -2}}));
    exec(&mut h, "view.maskOverlay", json!({"show": false}));
    let render = |h: &mut Headless| {
        assert!(h.settle(SETTLE));
        h.app.renderer.textures[&crate::render::Slot::Main].cpu_image().unwrap()
    };
    let light = |image: &egui::ColorImage| image.pixels.iter().map(|p| u64::from(p.g())).sum::<u64>();
    let edited = render(&mut h);
    let before = develop(&h);
    let undo = h.app.session.undo.len();
    assert!(h.view.accesskit.as_ref().unwrap().nodes.iter().any(|(_, n)| n.label() == Some("Show mask adjustments")));
    click(&mut h, "icon:maskEffects");
    assert!(light(&render(&mut h)) > light(&edited));
    assert_eq!(develop(&h), before);
    assert_eq!(h.app.session.undo.len(), undo);
    assert!(h.app.run(cmd, json!({"show": "off"})).is_err());
    assert!(h.app.mask_effects_hidden());
    assert_eq!(exec(&mut h, cmd, json!({"show": true}))["show"], true);
    let restored = render(&mut h);
    assert_eq!(light(&restored), light(&edited));
    assert!(restored == edited, "showing adjustments must restore every channel of every pixel");
    assert_eq!(develop(&h), before);

    exec(&mut h, "view.maskOverlayAll", json!({}));
    exec(&mut h, cmd, json!({}));
    assert!(matches!(crate::panels::detail::view_overlay(&h.app, &before), lightcraft_pipeline::Overlay::None));
    exec(&mut h, "mask.adjust", json!({"values": {"exposure": -1}}));
    assert!(!h.app.mask_effects_hidden(), "a new edit must be visible");
    assert!(h.app.ui.mask_overlay_all, "the preview keeps overlay preferences");
}

fn hidden_mask_preview() -> Headless {
    let mut h = detail("panel.masking");
    h.app.run("mask.add", json!({"kind":"linear"})).unwrap();
    h.app.run("view.maskEffects", json!({"show":false})).unwrap();
    assert!(h.app.mask_effects_hidden());
    h
}

#[test]
fn mask_effects_preview_ends_when_the_panel_reopens_between_frames() {
    let mut h = hidden_mask_preview();
    h.app.run("panel.close", json!({})).unwrap();
    h.app.run("panel.masking", json!({})).unwrap();
    assert_eq!(h.app.ui.right, RightPanel::Masking);
    assert!(!h.app.mask_effects_hidden());
}

#[test]
fn mask_effects_preview_ends_when_switching_photos_and_back_between_frames() {
    let mut h = hidden_mask_preview();
    let original = h.app.session.active().unwrap();
    let other = h.app.session.visible_cloned().into_iter().find(|&id| id != original).unwrap();
    for id in [other, original] {
        h.app.run("library.select", json!({"ids":[id]})).unwrap();
    }
    assert!(!h.app.mask_effects_hidden());
}

#[test]
fn mask_effects_preview_survives_an_unrelated_ui_change() {
    let mut h = hidden_mask_preview();
    let response = h.request("ui.set", json!({"histogram":false}), T);
    assert_eq!(response["ok"], true, "{response}");
    assert!(h.app.mask_effects_hidden());
}

#[test]
fn mask_effects_eye_is_disabled_outside_detail() {
    let mut h = detail("panel.masking");
    h.view.ctx.enable_accesskit();
    h.app.run("view.compare", json!({})).unwrap();
    h.app.run("mask.add", json!({"kind":"linear"})).unwrap();
    h.settle(SETTLE);
    assert!(!develop(&h).masks.is_empty());
    assert!(h.app.run("view.maskEffects", json!({})).is_err());
    let tree = h.view.accesskit.as_ref().unwrap();
    let (_, eye) = tree.nodes.iter().find(|(_, n)| n.label() == Some("Show mask adjustments")).unwrap();
    assert!(eye.is_disabled());
}

fn brush_at(h: &mut Headless, x: f64, y: f64) {
    pointer(h, json!([{"kind": "down", "x": x, "y": y}, {"kind": "up", "x": x, "y": y}]));
}

/// Evaluate the real composite, with a deterministic embedded sky matte (no AI model required).
fn mask_coverage(h: &Headless, mask: usize, x: usize, y: usize) -> f32 {
    use lightcraft_pipeline::{
        geometry::Frame,
        masks::{MatteKind, Mattes, evaluate_one},
    };
    use lightcraft_raster::{Image, Plane, Rgb32f};
    let d = develop(h);
    let mut sky = Image::<u8>::new(100, 100);
    sky.data.fill(255);
    let mut mattes = Mattes::default();
    mattes.push(MatteKind::Sky, sky);
    let a = evaluate_one(
        &d.masks[mask],
        &Frame::new(100, 100, &Default::default(), true),
        100,
        100,
        &Rgb32f::new(100, 100),
        &Plane::new(100, 100),
        0.0,
        Some(&mattes),
    );
    a.get(x, y)
}

#[test]
fn subtract_brush_removes_sky_coverage_and_add_restores_it() {
    let mut h = detail("panel.masking");
    let seg = lightcraft_develop::SegMask::from_logits(4, &[8.0; 16]);
    exec(&mut h, "mask.add", json!({"kind": "sky", "seg": seg}));
    let r = h.request("ui.set", json!({"brushSize": 0.15, "brushFeather": 0.0, "brushFlow": 100.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    click(&mut h, "button:maskSubComp");
    click(&mut h, "maskComp:subtract:brush");
    brush_at(&mut h, 0.5, 0.5);
    assert!(mask_coverage(&h, 0, 50, 50) < 0.01, "Subtract > Brush must remove sky coverage");
    assert!(mask_coverage(&h, 0, 10, 10) > 0.99, "unpainted sky stays selected");
    let subtracted = develop(&h);
    exec(&mut h, "edit.undo", json!({}));
    assert!(mask_coverage(&h, 0, 50, 50) > 0.99);
    exec(&mut h, "edit.redo", json!({}));
    assert_eq!(develop(&h).masks, subtracted.masks);

    // Renaming must not detach subsequent strokes from the subtract component.
    exec(&mut h, "mask.component", json!({"component": 1, "action": "rename", "name": "Sky cleanup"}));
    brush_at(&mut h, 0.25, 0.5);
    assert!(mask_coverage(&h, 0, 25, 50) < 0.01);
    assert_eq!(develop(&h).masks[0].components.len(), 2);

    // Erase removes paint from the subtract component, restoring the underlying sky.
    h.app.ui.brush_erase = true;
    brush_at(&mut h, 0.5, 0.5);
    assert!(mask_coverage(&h, 0, 50, 50) > 0.99);
    click(&mut h, "button:maskAddComp");
    click(&mut h, "maskComp:add:brush");
    brush_at(&mut h, 0.25, 0.5);
    assert!(mask_coverage(&h, 0, 25, 50) > 0.99, "Add must be composed after Subtract");
    assert_eq!(develop(&h).masks[0].components.len(), 3);
    h.settle(SETTLE);
}

/// The densities of the brush strokes of mask `mask`, in painting order.
fn stroke_densities(h: &Headless, mask: usize) -> Vec<f64> {
    develop(h).masks[mask]
        .components
        .iter()
        .flat_map(|c| match &c.shape {
            MaskShape::Brush { strokes } => strokes.iter().map(|s| s.density).collect(),
            _ => vec![],
        })
        .collect()
}

/// The Density slider caps what a stroke covers, as in Lightroom: a full-flow stroke at Density
/// 40 paints 40 %, however many of its dabs overlap, and keeps the density it was painted with
/// when the slider changes later.
#[test]
fn brush_density_caps_the_stroke() {
    let mut h = detail("panel.masking");
    click(&mut h, "maskNew:brush");
    let r = h.request("ui.set", json!({"brushSize": 0.15, "brushFeather": 0.0, "brushFlow": 100.0, "brushDensity": 40.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    // a short drag: dozens of overlapping dabs over the centre
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.4, "y": 0.5}, {"kind": "drag", "x": 0.5, "y": 0.5}, {"kind": "drag", "x": 0.6, "y": 0.5}, {"kind": "up", "x": 0.6, "y": 0.5}]),
    );
    assert_eq!(stroke_densities(&h, 0), [40.0]);
    let cover = mask_coverage(&h, 0, 50, 50);
    assert!((cover - 0.4).abs() < 0.01, "{cover}");
    // a later stroke at another density leaves the first one as it was
    let r = h.request("ui.set", json!({"brushDensity": 80.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    brush_at(&mut h, 0.15, 0.15);
    assert_eq!(stroke_densities(&h, 0), [40.0, 80.0]);
    let cover = mask_coverage(&h, 0, 50, 50);
    assert!((cover - 0.4).abs() < 0.01, "{cover}");
    h.settle(SETTLE);
}

/// Double-clicking Density resets it to full, its default, not to the slider's minimum; a
/// density of 0 set over the control channel paints at the slider's minimum instead of nothing.
#[test]
fn brush_density_resets_to_full_and_never_paints_at_zero() {
    let mut h = detail("panel.masking");
    let r = h.request("ui.resize", json!({"width": 1200, "height": 1400}), T);
    assert_eq!(r["ok"], true, "{r}");
    click(&mut h, "maskNew:brush");
    h.app.ui.brush_density = 30.0;
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "sliderLabel:ui.brushDensity", "count": 2, "fx": 0.1}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.brush_density, 100.0);
    // the other brush sliders still reset to their minimum
    (h.app.ui.brush_size, h.app.ui.brush_feather, h.app.ui.brush_flow) = (0.1, 40.0, 60.0);
    for id in ["ui.brushSize", "ui.brushFeather", "ui.brushFlow"] {
        // (half a second apart, so egui counts a new double-click rather than a third click)
        for _ in 0..40 {
            h.step();
        }
        let r = h.request("ui.clickWidget", json!({"id": format!("sliderLabel:{id}"), "count": 2, "fx": 0.1}), T);
        assert_eq!(r["ok"], true, "{id}: {r}");
    }
    assert_eq!((h.app.ui.brush_size, h.app.ui.brush_feather, h.app.ui.brush_flow), (1.0 / 400.0, 0.0, 1.0));
    let r = h.request("ui.set", json!({"brushDensity": 0.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    brush_at(&mut h, 0.5, 0.5);
    let d = develop(&h);
    let density = d.masks[0].components.iter().find_map(|c| match &c.shape {
        MaskShape::Brush { strokes } => strokes.first().map(|s| s.density),
        _ => None,
    });
    assert_eq!(density, Some(1.0));
}

/// A settings file from before Density paints at full density; one out of range is clamped.
#[test]
fn restored_brush_density_is_kept_in_range() {
    let old = serde_json::from_str::<crate::UiState>(r#"{"brushFlow": 30}"#).expect("settings").sanitized();
    assert_eq!((old.brush_flow, old.brush_density), (30.0, 100.0));
    for (saved, want) in [(0.0, 1.0), (55.0, 55.0), (1e9, 100.0)] {
        let s = serde_json::from_value::<crate::UiState>(json!({"brushDensity": saved})).expect("settings").sanitized();
        assert_eq!(s.brush_density, want);
    }
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(crate::UiState { brush_density: bad, ..Default::default() }.sanitized().brush_density, 100.0, "{bad}");
    }
}

#[test]
fn new_brush_starts_a_separate_mask_in_paint_mode() {
    let mut h = detail("panel.masking");
    let seg = lightcraft_develop::SegMask::from_logits(4, &[8.0; 16]);
    exec(&mut h, "mask.add", json!({"kind": "sky", "seg": seg}));
    let original = develop(&h).masks[0].clone();
    h.app.ui.brush_erase = true;
    h.app.ui.mask_overlay = false;
    click(&mut h, "maskNew:brush");
    assert_eq!(h.app.session.active_mask, Some(2));
    assert!(!h.app.ui.brush_erase);
    // a new mask has no settings: its overlay shows by itself (O stays as it was)
    assert!(!h.app.ui.mask_overlay);
    assert_eq!(crate::panels::detail::overlay_mask(&h.app, &develop(&h)).map(|m| m.id), Some(2));
    let r = h.request("ui.set", json!({"brushSize": 0.15, "brushFeather": 0.0, "brushFlow": 100.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    brush_at(&mut h, 0.5, 0.5);
    assert!(mask_coverage(&h, 1, 50, 50) > 0.99);
    h.app.ui.brush_erase = true;
    brush_at(&mut h, 0.5, 0.5);
    assert!(mask_coverage(&h, 1, 50, 50) < 0.01);
    exec(&mut h, "edit.undo", json!({}));
    assert!(mask_coverage(&h, 1, 50, 50) > 0.99);
    assert_eq!(develop(&h).masks[0], original);
    h.settle(SETTLE);
}

#[test]
fn mask_adjustments_hide_overlay_without_disabling_the_mask() {
    use lightcraft_pipeline::Overlay;
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "linear", "start": [0.5, 0.2], "end": [0.5, 0.7]}));
    let shown = |h: &Headless| matches!(crate::panels::detail::view_overlay(&h.app, &develop(h)), Overlay::Mask { .. });
    // a mask without settings shows what it selects, by itself (O is off)
    assert!(!h.app.ui.mask_overlay);
    assert!(shown(&h), "a new mask shows its overlay");

    // Changing the shape needs the overlay; changing the image needs an unobscured preview.
    exec(&mut h, "mask.refine", json!({"value": 10.0}));
    assert!(shown(&h), "Refine Edges is the mask's shape, not a setting");
    // (a short window, so the panel's sliders are below its first screen)
    h.request("ui.resize", json!({"width": 1200.0, "height": 520.0}), T);
    h.settle(SETTLE);
    // The dock header pushes this adjustment below the initial viewport. Exercise the
    // actual visible slider rather than sending a synthetic click outside its clipped body.
    let panel = h.app.widgets.iter().find(|(id, _)| id == "panel:right_panel").unwrap().1;
    let slider = h.app.widgets.iter().find(|(id, _)| id == "slider:exposure").unwrap().1;
    assert!(!panel.contains_rect(slider), "exposure initially needs scrolling: {slider:?} in {panel:?}");
    h.request("ui.move", json!({"x": panel.center().x, "y": panel.center().y}), T);
    h.request("ui.scroll", json!({"dy": -160.0}), T);
    h.settle(SETTLE);
    let slider = h.app.widgets.iter().find(|(id, _)| id == "slider:exposure").unwrap().1;
    assert!(panel.contains_rect(slider), "exposure is visible before clicking: {slider:?} in {panel:?}");
    let r = h.request("ui.clickWidget", json!({"id": "slider:exposure", "fx": 0.7}), T);
    assert_eq!(r["ok"], true, "{r}");
    let d = develop(&h);
    assert!(d.masks[0].adjust.exposure > 0.0);
    assert!(d.masks[0].visible, "hiding the overlay must not disable the mask");
    // the pointer is off the row and the pin: a mask with settings shows its effect, not the overlay
    h.app.ui.mask_hover = None;
    h.app.ui.mask_hover_prev = None;
    assert_eq!(crate::panels::detail::view_overlay(&h.app, &d), Overlay::None, "a mask with settings never shows by itself");
    let mask = d.masks[0].clone();

    let r = h.request("ui.key", json!({"key": "o"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.ui.mask_overlay, "O shows the overlay on request");
    assert_eq!(develop(&h).masks[0], mask, "toggling the overlay leaves the mask and its effect unchanged");
    assert!(shown(&h));
    // a slider at work hides even an overlay switched on with O; it comes back when let go
    h.app.ui.dragging_control = Some("exposure".into());
    assert_eq!(crate::panels::detail::view_overlay(&h.app, &develop(&h)), Overlay::None, "nothing shows while a slider is at work");
    h.app.ui.dragging_control = None;
    assert!(shown(&h));

    // Ctrl+Shift+O / Cmd+Shift+O shows every visible mask's region at once (the new command), ahead of the selected
    // mask overlay so it is not shadowed by the single-mask overlay.
    exec(&mut h, "view.maskOverlayAll", json!({}));
    assert!(h.app.ui.mask_overlay_all, "the all-masks overlay command turns it on");
    assert!(matches!(crate::panels::detail::view_overlay(&h.app, &develop(&h)), Overlay::AllMasks { .. }));
    exec(&mut h, "view.maskOverlayAll", json!({}));
    assert!(!h.app.ui.mask_overlay_all, "the all-masks overlay command toggles it off");
    assert!(!matches!(crate::panels::detail::view_overlay(&h.app, &develop(&h)), Overlay::AllMasks { .. }));

    // O stays on through edits: failed ones, global adjustments and the mask's own values
    assert!(h.app.run("mask.adjust", json!({"id": 999, "values": {"exposure": 1.0}})).is_err());
    assert!(h.app.ui.mask_overlay);
    exec(&mut h, "develop.set", json!({"control": "light.exposure", "value": 0.5}));
    assert!(h.app.ui.mask_overlay);
    for values in [json!({"exposure": 0.0}), json!({"saturation": 20.0}), json!({"amount": 50.0})] {
        exec(&mut h, "mask.adjust", json!({"values": values}));
        assert!(h.app.ui.mask_overlay && shown(&h), "{values}");
    }
    h.settle(SETTLE);
}

/// One overlay rule replaces showing the overlay again on every new, picked, duplicated or extended
/// mask (issue #1800): a mask without settings shows what it selects by itself; picking a mask that
/// has settings, adding a part to it or duplicating it shows its effect, so it can be judged; the
/// pointer on one of its component rows (or its pin), or O, shows its overlay on request.
#[test]
fn a_mask_shows_its_overlay_by_itself_only_without_settings() {
    use lightcraft_pipeline::Overlay;
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "linear", "start": [0.5, 0.2], "end": [0.5, 0.7]}));
    let first = h.app.session.active_mask.unwrap();
    let off_rows = |h: &mut Headless| {
        h.app.ui.mask_hover = None;
        h.app.ui.mask_hover_prev = None;
    };
    let shown = |h: &Headless| matches!(crate::panels::detail::view_overlay(&h.app, &develop(h)), Overlay::Mask { .. });
    assert!(shown(&h), "a new mask without settings shows its overlay");
    exec(&mut h, "mask.adjust", json!({"values": {"exposure": 0.5}}));
    off_rows(&mut h);
    assert!(!shown(&h), "with settings it shows its effect");
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.4, 0.5], "rx": 0.2, "ry": 0.2}));
    off_rows(&mut h);
    assert!(shown(&h), "a new mask shows its overlay");
    let r = h.request("ui.clickWidget", json!({"id": format!("mask:{first}")}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.session.active_mask, Some(first));
    off_rows(&mut h);
    assert!(!shown(&h), "picking a mask with settings shows its effect, not the overlay");
    for (cmd, params) in
        [("mask.addComponent", json!({"kind": "radial", "op": "add", "center": [0.6, 0.5], "rx": 0.1, "ry": 0.1})), ("mask.duplicate", json!({}))]
    {
        exec(&mut h, cmd, params);
        off_rows(&mut h);
        assert!(!shown(&h), "{cmd} on a mask with settings shows its effect");
    }
    // on request: the pointer on one of its component rows (or its pin), or O
    h.app.ui.mask_hover = h.app.session.active().zip(h.app.session.active_mask);
    assert!(shown(&h), "the pointer on a component row shows the overlay");
    off_rows(&mut h);
    h.request("ui.key", json!({"key": "o"}), T);
    assert!(shown(&h), "O shows it");
    h.settle(SETTLE);
}

/// O hides a mask's automatic overlay until O shows it again: hiding another mask's doesn't bring
/// the first one's back.
#[test]
fn each_mask_hidden_with_o_stays_hidden() {
    use lightcraft_pipeline::Overlay;
    let mut h = detail("panel.masking");
    let shown = |h: &Headless| matches!(crate::panels::detail::view_overlay(&h.app, &develop(h)), Overlay::Mask { .. });
    exec(&mut h, "mask.add", json!({"kind": "linear", "start": [0.5, 0.2], "end": [0.5, 0.7]}));
    let a = h.app.session.active_mask.unwrap();
    h.request("ui.key", json!({"key": "o"}), T);
    assert!(!shown(&h), "A hidden");
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.4, 0.5], "rx": 0.2, "ry": 0.2}));
    h.app.ui.mask_hover = None;
    h.app.ui.mask_hover_prev = None;
    assert!(shown(&h), "B, new, shows");
    h.request("ui.key", json!({"key": "o"}), T);
    assert!(!shown(&h), "B hidden");
    exec(&mut h, "mask.select", json!({"id": a}));
    h.app.ui.mask_hover = None;
    h.app.ui.mask_hover_prev = None;
    assert!(!shown(&h), "A is still hidden");
    h.request("ui.key", json!({"key": "o"}), T);
    assert!(shown(&h), "O shows A again");
    h.settle(SETTLE);
}

/// Which hover shows a mask's overlay (the user's test notes, 31 Oct): the mask's own row (name, eye, menu)
/// shows none, so its eye can judge the effect with nothing over the photo; a component row under it shows the
/// whole mask's overlay; the pin shows it; a mask without settings keeps its overlay, also over its own row; O still
/// shows and hides it; dragging the pin hides it while it moves.
#[test]
fn the_mask_row_shows_no_overlay_and_a_component_row_does() {
    use lightcraft_pipeline::Overlay;
    let mut h = detail("panel.masking");
    let steps = |h: &mut Headless| {
        h.step();
        h.step();
    };
    let ask = |h: &mut Headless, method: &str, params: serde_json::Value| {
        let r = h.request(method, params.clone(), T);
        assert_eq!(r["ok"], true, "{method} {params}: {r}");
    };
    let shown = |h: &Headless| matches!(crate::panels::detail::view_overlay(&h.app, &develop(h)), Overlay::Mask { .. });
    let visible = |h: &Headless, id: u32| develop(h).masks.iter().find(|m| m.id == id).is_some_and(|m| m.visible);
    let canvas = h.app.canvas_rect.expect("the loupe");
    let away = json!({"x": canvas.left() + 6.0, "y": canvas.top() + 6.0});
    // a mask without settings: its overlay stays, whatever is hovered
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5]}));
    let mid = h.app.session.active_mask.expect("selected");
    steps(&mut h);
    ask(&mut h, "ui.hoverWidget", json!({"id": format!("mask:{mid}")}));
    steps(&mut h);
    assert!(shown(&h), "no settings yet: shown, also over its own row");
    // with settings: its own row and its eye show nothing; the eye switches the effect
    exec(&mut h, "mask.adjust", json!({"values": {"exposure": 1.0}}));
    ask(&mut h, "ui.hoverWidget", json!({"id": format!("mask:{mid}")}));
    steps(&mut h);
    assert!(!shown(&h), "the pointer on the mask's own row shows no overlay");
    ask(&mut h, "ui.clickWidget", json!({"id": format!("maskVisible:{mid}")}));
    steps(&mut h);
    assert!(!visible(&h, mid), "the eye switched the effect off");
    assert!(!shown(&h), "with nothing over the photo");
    ask(&mut h, "ui.clickWidget", json!({"id": format!("maskVisible:{mid}")}));
    steps(&mut h);
    assert!(visible(&h, mid) && !shown(&h), "and on again, still with no overlay");
    // a component row: the whole mask's overlay
    exec(&mut h, "mask.addComponent", json!({"op": "subtract", "kind": "linear", "start": [0.5, 0.0], "end": [0.5, 0.3]}));
    steps(&mut h);
    for i in 0..2 {
        ask(&mut h, "ui.hoverWidget", json!({"id": format!("component:{i}")}));
        steps(&mut h);
        assert!(shown(&h), "the pointer on component {i} shows the mask's overlay");
        assert_eq!(h.app.ui.mask_hover.or(h.app.ui.mask_hover_prev).map(|(_, m)| m), Some(mid), "the whole mask");
    }
    ask(&mut h, "ui.move", away.clone());
    steps(&mut h);
    assert!(!shown(&h), "leaving the row hides it");
    // the pin
    let img = h.app.image_rect.expect("the photo on screen");
    ask(&mut h, "ui.move", json!({"x": img.center().x, "y": img.center().y}));
    steps(&mut h);
    assert!(shown(&h), "the pointer on the pin shows the overlay");
    // dragging the pin: hidden while it moves
    pointer(&mut h, json!([{"kind": "down", "x": 0.5, "y": 0.5}, {"kind": "drag", "x": 0.53, "y": 0.52}, {"kind": "drag", "x": 0.56, "y": 0.54}]));
    steps(&mut h);
    assert!(crate::panels::detail::mask_gesture(&h.app), "the pin is being dragged: {:?}", h.app.gesture);
    assert!(!shown(&h), "no overlay while the pin is dragged");
    pointer(&mut h, json!([{"kind": "up", "x": 0.56, "y": 0.54}]));
    steps(&mut h);
    ask(&mut h, "ui.move", away);
    steps(&mut h);
    assert!(!shown(&h));
    // O over its own row
    ask(&mut h, "ui.hoverWidget", json!({"id": format!("mask:{mid}")}));
    exec(&mut h, "view.maskOverlay", json!({"show": true}));
    steps(&mut h);
    assert!(shown(&h), "O shows it, even over its own row");
    exec(&mut h, "view.maskOverlay", json!({"show": false}));
    steps(&mut h);
    assert!(!shown(&h), "and hides it");
}

/// The pointer on a mask's row, and O hiding a mask's automatic overlay, belong to that photo: on
/// another photo a mask with the same id is another mask.
#[test]
fn a_mask_hovered_or_hidden_on_one_photo_says_nothing_about_another() {
    use lightcraft_pipeline::Overlay;
    let mut h = detail("panel.masking");
    let first = h.app.session.active().unwrap();
    exec(&mut h, "mask.add", json!({"kind": "linear", "start": [0.5, 0.2], "end": [0.5, 0.7]}));
    let mask = h.app.session.active_mask.unwrap();
    let shown = |h: &Headless| matches!(crate::panels::detail::view_overlay(&h.app, &develop(h)), Overlay::Mask { .. });
    // O hides the fresh mask's overlay on this photo
    h.request("ui.key", json!({"key": "o"}), T);
    assert!(!shown(&h));
    assert_eq!(h.app.ui.mask_overlay_hidden, vec![(first, mask)]);
    // another photo with a fresh mask of the same id still shows it
    let other = h.app.session.visible_cloned().into_iter().find(|p| *p != first).unwrap();
    exec(&mut h, "library.select", json!({"ids": [other.0]}));
    exec(&mut h, "mask.add", json!({"kind": "linear", "start": [0.5, 0.2], "end": [0.5, 0.7]}));
    assert_eq!(h.app.session.active(), Some(other));
    assert_eq!(h.app.session.active_mask, Some(mask), "the same id on the other photo");
    h.app.ui.mask_hover = None;
    h.app.ui.mask_hover_prev = None;
    assert!(shown(&h), "hidden on the first photo only");
    // a hover left over from the first photo doesn't count here
    exec(&mut h, "mask.adjust", json!({"values": {"exposure": 0.5}}));
    h.app.ui.mask_hover_prev = Some((first, mask));
    assert!(!shown(&h), "the first photo's hover is not this photo's");
    h.settle(SETTLE);
}

#[test]
fn radial_body_drag_moves_rotated_components_and_undoes_once() {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "luminanceRange"}));
    exec(&mut h, "mask.addComponent", json!({"kind": "radial", "op": "add", "center": [0.45, 0.5], "rx": 0.22, "ry": 0.1, "angle": 40}));
    let before = develop(&h);
    // Well away from the pin and edge/rotation grips, inside a rotated ellipse.
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.51, "y": 0.56}, {"kind": "drag", "x": 0.54, "y": 0.58},
        {"kind": "drag", "x": 0.61, "y": 0.66}, {"kind": "up", "x": 0.61, "y": 0.66}]),
    );
    let after = develop(&h);
    let MaskShape::Radial { center, rx, ry, angle, feather, invert } = &after.masks[0].components[1].shape else { panic!("radial") };
    assert!((center.x - 0.55).abs() < 0.005 && (center.y - 0.6).abs() < 0.005, "{center:?}");
    let MaskShape::Radial { rx: old_rx, ry: old_ry, angle: old_angle, feather: old_feather, invert: old_invert, .. } =
        &before.masks[0].components[1].shape
    else {
        panic!("radial")
    };
    assert_eq!((rx, ry, angle, feather, invert), (old_rx, old_ry, old_angle, old_feather, old_invert));
    assert_eq!(after.masks[0].components[0], before.masks[0].components[0], "only the hit component moves");
    exec(&mut h, "edit.undo", json!({}));
    assert_eq!(develop(&h), before, "one undo reverses the entire drag");
    exec(&mut h, "edit.redo", json!({}));
    assert_eq!(develop(&h), after);
    // The bounding-box corner is outside the ellipse, even for an inverted radial mask.
    exec(&mut h, "mask.component", json!({"component": 1, "action": "invert"}));
    let outside_before = develop(&h);
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.35, "y": 0.75}, {"kind": "drag", "x": 0.4, "y": 0.8},
        {"kind": "up", "x": 0.4, "y": 0.8}]),
    );
    assert_eq!(develop(&h), outside_before, "outside the ellipse must not move it");
    // Hiding pins does not disable dragging the selected ellipse body.
    exec(&mut h, "view.maskPins", json!({"show": false}));
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.61, "y": 0.66}, {"kind": "drag", "x": 0.66, "y": 0.71},
        {"kind": "up", "x": 0.66, "y": 0.71}]),
    );
    let MaskShape::Radial { center, .. } = develop(&h).masks[0].components[1].shape.clone() else { panic!("radial") };
    assert!((center.x - 0.6).abs() < 0.005 && (center.y - 0.65).abs() < 0.005, "{center:?}");
}

#[test]
fn radial_body_drag_keeps_resize_and_rotation_handles() {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5], "rx": 0.18, "ry": 0.1}));
    for handle in [1, 5] {
        let widget = format!("maskHandle:1:0:{handle}");
        let rect = h.app.widgets.iter().find(|(id, _)| *id == widget).unwrap().1;
        let image = h.app.image_rect.unwrap();
        let q = rect.center();
        let x = (q.x - image.left()) / image.width();
        let y = (q.y - image.top()) / image.height();
        pointer(
            &mut h,
            json!([{"kind": "down", "x": x, "y": y}, {"kind": "drag", "x": x + 0.03, "y": y + 0.03},
            {"kind": "up", "x": x + 0.03, "y": y + 0.03}]),
        );
        let MaskShape::Radial { center, rx, angle, .. } = develop(&h).masks[0].components[0].shape.clone() else { panic!("radial") };
        assert!((center.x - 0.5).abs() < 0.005 && (center.y - 0.5).abs() < 0.005, "a handle must not translate the mask");
        if handle == 1 {
            assert!(rx > 0.19, "resize grip changes radius");
        } else {
            assert!(angle.abs() > 1.0, "rotation grip changes angle");
        }
    }
}

#[test]
fn mask_overlay_color_refuses_anything_but_six_hex_digits() {
    let mut h = detail("panel.masking");
    exec(&mut h, "view.maskOverlayColor", json!({"color": "#2870f0"}));
    for bad in ["#+f+f+f", "+12345", "#-0-0-0", "##ffffff"] {
        let r = h.request("engine.execute", json!({"command": "view.maskOverlayColor", "params": {"color": bad}}), T);
        assert_eq!(r["ok"], false, "{bad:?} is not a colour: {r}");
        assert_eq!(h.app.ui.mask_overlay_color, [0x28, 0x70, 0xf0], "{bad:?} leaves the overlay colour alone");
    }
    exec(&mut h, "view.maskOverlayColor", json!({"color": "e63228"}));
    assert_eq!(h.app.ui.mask_overlay_color, [0xe6, 0x32, 0x28]);
    exec(&mut h, "view.maskOverlayColor", json!({"color": [10, 20, 30]}));
    assert_eq!(h.app.ui.mask_overlay_color, [10, 20, 30]);
}

#[test]
fn ui_set_refuses_a_custom_overlay_colour_the_colour_in_use_would_replace() {
    let mut h = detail("panel.masking");
    exec(&mut h, "view.maskOverlayColor", json!({"color": "#2870f0"}));
    let r = h.request("ui.set", json!({"maskOverlayCustomColor": [10, 20, 30]}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(h.app.ui.overlay_custom_color(), Some([0x28, 0x70, 0xf0]));
    // the colour in use as the custom one, or a preset in use, is kept
    let r = h.request("ui.set", json!({"maskOverlayCustomColor": [0x28, 0x70, 0xf0]}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, "view.maskOverlayColor", json!({"color": "#e61e28"}));
    let r = h.request("ui.set", json!({"maskOverlayCustomColor": [10, 20, 30]}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.overlay_custom_color(), Some([10, 20, 30]));
}

#[test]
fn ui_set_of_the_overlay_colour_alone_keeps_the_custom_colour_a_preset_pick_would() {
    let mut h = detail("panel.masking");
    // a stored custom colour, a preset in use
    exec(&mut h, "view.maskOverlayColor", json!({"color": "#0a141e"}));
    exec(&mut h, "view.maskOverlayColor", json!({"color": "#e61e28"}));
    // a colour alone replaces the custom one, as the command does, and a preset pick then keeps it
    let r = h.request("ui.set", json!({"maskOverlayColor": [1, 2, 3]}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.overlay_custom_color(), Some([1, 2, 3]));
    assert_eq!(h.app.ui.mask_overlay_custom_color, Some([1, 2, 3]), "the reply and the saved settings agree");
    exec(&mut h, "view.maskOverlayColor", json!({"color": "#e61e28"}));
    assert_eq!(h.app.ui.overlay_custom_color(), Some([1, 2, 3]));
    // a preset alone, from a colour in use that was never stored, keeps that colour
    h.app.ui.mask_overlay_color = [4, 5, 6];
    h.app.ui.mask_overlay_custom_color = None;
    let r = h.request("ui.set", json!({"maskOverlayColor": [230, 30, 40]}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.overlay_custom_color(), Some([4, 5, 6]));
    // a stored colour sent back with the preset in use is accepted
    let r = h.request("ui.set", json!({"maskOverlayColor": [230, 30, 40], "maskOverlayCustomColor": [4, 5, 6]}), T);
    assert_eq!(r["ok"], true, "{r}");
}

#[test]
fn mask_overlay_keys_and_pins() {
    use lightcraft_pipeline::{MaskView, Overlay};
    let mut h = detail("panel.masking");
    assert_eq!(h.app.ui.right, RightPanel::Masking);
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.3, 0.4], "rx": 0.1, "ry": 0.1}));
    exec(&mut h, "mask.add", json!({"kind": "linear", "start": [0.7, 0.2], "end": [0.7, 0.6]}));
    assert_eq!(h.app.session.active_mask, Some(2));
    // the loupe asks the renderer for the selected mask's overlay
    let d = develop(&h);
    let o = crate::panels::detail::view_overlay(&h.app, &d);
    assert_eq!(o, Overlay::Mask { id: 2, view: MaskView::Color, color: [230, 30, 40], opacity: 50 });
    // O toggles it, Shift+O cycles the colour (and leaves the crop overlay alone)
    h.request("ui.key", json!({"key": "o"}), T);
    assert!(!h.app.ui.mask_overlay);
    assert_eq!(crate::panels::detail::view_overlay(&h.app, &d), Overlay::None);
    h.request("ui.key", json!({"key": "o"}), T);
    let crop = h.app.ui.crop_overlay;
    let colour = h.app.ui.mask_overlay_color;
    h.request("ui.key", json!({"key": "o", "shift": true}), T);
    assert_ne!(h.app.ui.mask_overlay_color, colour, "the next overlay colour");
    assert_eq!(h.app.ui.mask_overlay_mode, "color", "the mode stays");
    assert_eq!(h.app.ui.crop_overlay, crop);
    exec(&mut h, "view.maskOverlayMode", json!({"mode": "whiteOnBlack"}));
    exec(&mut h, "view.maskOverlayColor", json!({"color": "#2870f0", "opacity": 80}));
    assert_eq!((h.app.ui.mask_overlay_color, h.app.ui.mask_overlay_opacity), ([0x28, 0x70, 0xf0], 80.0));
    let r = h.request("engine.execute", json!({"command": "view.maskOverlayMode", "params": {"mode": "nope"}}), T);
    assert_eq!(r["ok"], false, "{r}");
    // clicking another mask's pin selects that mask
    pointer(&mut h, json!([{"kind": "down", "x": 0.3, "y": 0.4}, {"kind": "up", "x": 0.3, "y": 0.4}]));
    assert_eq!(h.app.session.active_mask, Some(1));
    // dragging a pin moves its component (one undo step)
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.3, "y": 0.4}, {"kind": "drag", "x": 0.35, "y": 0.45}, {"kind": "drag", "x": 0.5, "y": 0.6}, {"kind": "up", "x": 0.5, "y": 0.6}]),
    );
    let MaskShape::Radial { center, .. } = develop(&h).masks[0].components[0].shape.clone() else { panic!("radial") };
    assert!((center.x - 0.5).abs() < 0.02 && (center.y - 0.6).abs() < 0.02, "{center:?}");
    // dragging the linear gradient's pin (a non-selected mask) selects and moves it
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.7, "y": 0.4}, {"kind": "drag", "x": 0.72, "y": 0.4}, {"kind": "drag", "x": 0.8, "y": 0.4}, {"kind": "up", "x": 0.8, "y": 0.4}]),
    );
    assert_eq!(h.app.session.active_mask, Some(2));
    let MaskShape::Linear { start, end } = develop(&h).masks[1].components[0].shape.clone() else { panic!("linear") };
    assert!((start.x - 0.8).abs() < 0.02 && (end.x - 0.8).abs() < 0.02 && (start.y - 0.2).abs() < 0.02, "{start:?} {end:?}");
    // hidden pins can't be grabbed
    exec(&mut h, "view.maskPins", json!({"show": false}));
    pointer(&mut h, json!([{"kind": "down", "x": 0.5, "y": 0.6}, {"kind": "up", "x": 0.5, "y": 0.6}]));
    assert_eq!(h.app.session.active_mask, Some(2));
    h.settle(SETTLE);
}

/// Issue #3049: Show Pins draws a pin for an Object mask (at its first click) and a Describe
/// mask (on what its segmentation found). Clicking one selects its mask; dragging it leaves the
/// mask and the History alone, since neither can be moved.
#[test]
fn object_and_describe_masks_show_pins_that_select_but_do_not_move() {
    use lightcraft_develop::SegMask;
    use lightcraft_geom::Point;
    let mut h = detail("panel.masking");
    // a 16 × 16 segmentation found in columns 2..=5, rows 10..=13: centred on (0.25, 0.75)
    let blob: Vec<f32> = (0..16 * 16).map(|i| if (2..=5).contains(&(i % 16)) && (10..=13).contains(&(i / 16)) { 8.0 } else { -8.0 }).collect();
    let seg = SegMask::from_logits(16, &blob);
    let object = MaskShape::Object { hint: vec![Point::new(0.6, 0.5)], exclude: vec![], seg: Some(seg.clone()), detail: vec![], edge: 0.0 };
    let prompt = MaskShape::Prompt { text: "the boat".into(), seg: Some(seg), detail: vec![], edge: 0.0 };
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5], "rx": 0.1, "ry": 0.1}));
    exec(&mut h, "mask.update", json!({"id": 1, "shape": object}));
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5], "rx": 0.1, "ry": 0.1}));
    exec(&mut h, "mask.update", json!({"id": 2, "shape": prompt}));
    assert_eq!(h.app.session.active_mask, Some(2));
    // pins shown without the pointer over the photo
    exec(&mut h, "view.toolOverlay", json!({"mode": "always"}));
    h.settle(SETTLE);
    let pin_at = |h: &Headless, id: &str| h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| r.center());
    let (Some(object_pin), Some(prompt_pin)) = (pin_at(&h, "maskPin:1:0"), pin_at(&h, "maskPin:2:0")) else {
        panic!("both masks have a pin: {:?}", h.app.widgets.iter().filter(|(w, _)| w.starts_with("maskPin:")).collect::<Vec<_>>())
    };
    // the Describe pin sits on what was found, right of and below the Object's
    assert!(prompt_pin.x < object_pin.x && prompt_pin.y > object_pin.y, "{object_pin:?} {prompt_pin:?}");
    // clicking a pin selects its mask
    pointer(&mut h, json!([{"kind": "down", "x": 0.6, "y": 0.5}, {"kind": "up", "x": 0.6, "y": 0.5}]));
    assert_eq!(h.app.session.active_mask, Some(1));
    pointer(&mut h, json!([{"kind": "down", "x": 0.25, "y": 0.75}, {"kind": "up", "x": 0.25, "y": 0.75}]));
    assert_eq!(h.app.session.active_mask, Some(2));
    // dragging one changes nothing and adds no History step
    let id = h.app.session.active().expect("active photo");
    let before = h.app.session.catalog.photo(id).expect("photo").clone();
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.6, "y": 0.5}, {"kind": "drag", "x": 0.65, "y": 0.55}, {"kind": "drag", "x": 0.8, "y": 0.7}, {"kind": "up", "x": 0.8, "y": 0.7}]),
    );
    assert_eq!(h.app.session.active_mask, Some(1), "the press still selects the mask");
    let after = h.app.session.catalog.photo(id).expect("photo").clone();
    assert_eq!((after.develop.clone(), after.history.len()), (before.develop.clone(), before.history.len()));
    h.settle(SETTLE);
}

/// Issue #3049: with the Object tool on, a click on another mask's pin selects that mask instead
/// of adding an Object click to the selected one. The tool stays on for an Object mask (its
/// clicks refine it) and goes off for a mask with no Object selection to refine.
#[test]
fn the_object_tool_selects_the_mask_whose_pin_is_clicked() {
    use lightcraft_geom::Point;
    let mut h = detail("panel.masking");
    // no SAM 3 model here: a stray Object click would offer the download or show an error
    let dir = std::env::temp_dir().join(format!("lc-ui-pin-object-{}", std::process::id()));
    h.app.session.segmenter.dir = Some(dir.clone());
    h.app.session.segmenter.mirrors_file = Some(dir.join("none.txt"));
    let object = |at: Point| MaskShape::Object { hint: vec![at], exclude: vec![], seg: None, detail: vec![], edge: 0.0 };
    let radial = json!({"kind": "radial", "center": [0.5, 0.5], "rx": 0.1, "ry": 0.1});
    exec(&mut h, "mask.add", radial.clone());
    exec(&mut h, "mask.update", json!({"id": 1, "shape": object(Point::new(0.6, 0.5))}));
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.2, 0.8], "rx": 0.05, "ry": 0.05}));
    exec(&mut h, "mask.add", radial);
    exec(&mut h, "mask.update", json!({"id": 3, "shape": object(Point::new(0.3, 0.3))}));
    assert_eq!(h.app.session.active_mask, Some(3));
    exec(&mut h, "view.toolOverlay", json!({"mode": "always"}));
    h.app.ui.tool = "object".into();
    h.settle(SETTLE);
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone());
    let before = develop(&h).masks;
    // the Object mask's pin: it is selected, its clicks and the selected mask's stay as they were
    pointer(&mut h, json!([{"kind": "down", "x": 0.6, "y": 0.5}, {"kind": "up", "x": 0.6, "y": 0.5}]));
    h.settle(SETTLE);
    assert_eq!(h.app.session.active_mask, Some(1), "the pinned mask is selected");
    assert_eq!(develop(&h).masks, before, "no Object click was added to any mask");
    assert_eq!(h.app.ui.dialog, None, "no Object click was tried");
    assert_eq!(h.app.ui.toast.as_ref().map(|t| t.0.clone()).filter(|t| Some(t) != toast.as_ref()), None, "no error");
    assert_eq!(h.app.ui.tool, "object", "the tool stays on to refine the Object mask");
    // the Radial mask's pin: selected, and the Object tool goes off (nothing for it to refine)
    pointer(&mut h, json!([{"kind": "down", "x": 0.2, "y": 0.8}, {"kind": "up", "x": 0.2, "y": 0.8}]));
    h.settle(SETTLE);
    assert_eq!(h.app.session.active_mask, Some(2));
    assert_eq!(develop(&h).masks, before);
    assert_eq!(h.app.ui.tool, "", "the Object tool is off");
    assert_eq!(h.app.ui.dialog, None);
}

/// Issue #3049: with the Object tool on, a click on the selected Object mask's own pin adds no
/// near-copy of its first click (which would use up one of its limited Object clicks): its
/// clicks stay as they were, it stays selected and no error is shown.
#[test]
fn the_object_tool_adds_no_click_on_the_selected_masks_own_pin() {
    use lightcraft_geom::Point;
    let mut h = detail("panel.masking");
    // no SAM 3 model here: a stray Object click would offer the download or show an error
    let dir = std::env::temp_dir().join(format!("lc-ui-own-pin-object-{}", std::process::id()));
    h.app.session.segmenter.dir = Some(dir.clone());
    h.app.session.segmenter.mirrors_file = Some(dir.join("none.txt"));
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5], "rx": 0.1, "ry": 0.1}));
    let object = MaskShape::Object { hint: vec![Point::new(0.6, 0.5)], exclude: vec![], seg: None, detail: vec![], edge: 0.0 };
    exec(&mut h, "mask.update", json!({"id": 1, "shape": object}));
    assert_eq!(h.app.session.active_mask, Some(1));
    exec(&mut h, "view.toolOverlay", json!({"mode": "always"}));
    h.app.ui.tool = "object".into();
    h.settle(SETTLE);
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone());
    let before = develop(&h).masks;
    // a little off the pin's centre, as a hand clicks it
    pointer(&mut h, json!([{"kind": "down", "x": 0.601, "y": 0.501}, {"kind": "up", "x": 0.601, "y": 0.501}]));
    h.settle(SETTLE);
    assert_eq!(develop(&h).masks, before, "no Object click was added");
    assert_eq!(h.app.session.active_mask, Some(1), "the mask stays selected");
    assert_eq!(h.app.ui.dialog, None, "no Object click was tried");
    assert_eq!(h.app.ui.toast.as_ref().map(|t| t.0.clone()).filter(|t| Some(t) != toast.as_ref()), None, "no error");
    assert_eq!(h.app.ui.tool, "object", "the tool stays on");
}

/// #2210: Ctrl+Shift+O (the all-masks overlay) draws the white outline of every visible
/// Radial/Linear mask, not just the selected one — but only the selected mask registers
/// `maskHandle:` elements, so nothing else becomes draggable.
#[test]
fn all_masks_overlay_outlines_every_visible_mask_but_only_the_selected_one_is_draggable() {
    let mut h = detail("panel.masking");
    // Two visible radial masks; mask 2 ends up selected (mask.add selects the new one).
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.3, 0.5], "rx": 0.12, "ry": 0.12}));
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.7, 0.5], "rx": 0.12, "ry": 0.12}));
    exec(&mut h, "view.maskOverlayAll", json!({}));
    assert!(h.app.ui.mask_overlay_all);
    assert_eq!(h.app.session.active_mask, Some(2));
    // Pins add their own <maskPin:…> elements; keep them out of the handle count.
    exec(&mut h, "view.maskPins", json!({"show": false}));
    h.settle(SETTLE);

    let handles_of = |h: &Headless, id: usize| h.app.widgets.iter().filter(|(w, _)| w.starts_with(&format!("maskHandle:{id}:"))).count();
    // The selected mask keeps its 4 edge handles and its rotation grip.
    assert_eq!(handles_of(&h, 2), 5, "the selected mask keeps its handles");
    // The other visible mask draws its outline but registers no handle: it is not draggable.
    assert_eq!(handles_of(&h, 1), 0, "an unselected mask must not become draggable");
    // …while a mask with no components has nothing to outline and nothing to grab either.
    exec(&mut h, "mask.add", json!({"kind": "luminanceRange"}));
    exec(&mut h, "mask.addComponent", json!({"kind": "radial", "op": "add", "center": [0.5, 0.8], "rx": 0.08, "ry": 0.08}));
    assert_eq!(h.app.session.active_mask, Some(3));
    assert_eq!(handles_of(&h, 1), 0);
    h.settle(SETTLE);
}

/// #2210: the outlines of *unselected* masks are painted, not registered as widgets, so the way to
/// observe them is the rendered pixels. With the all-masks overlay on, the unselected mask's
/// ellipse edge must carry white stroke pixels the photo alone does not have.
#[test]
fn all_masks_overlay_paints_the_outline_of_an_unselected_mask() {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.3, 0.5], "rx": 0.12, "ry": 0.12}));
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.7, 0.5], "rx": 0.12, "ry": 0.12}));
    assert_eq!(h.app.session.active_mask, Some(2));
    exec(&mut h, "view.maskPins", json!({"show": false}));

    // Sample the whole canvas: the outline is white (alpha 170) over the photo, so the overlay adds
    // near-white pixels along the unselected mask's ellipse edge.
    let white_pixels = |h: &mut Headless, on: bool| -> usize {
        let overlay = h.app.ui.mask_overlay_all;
        if overlay != on {
            exec(h, "view.maskOverlayAll", json!({}));
        }
        assert_eq!(h.app.ui.mask_overlay_all, on);
        h.settle(SETTLE);
        let px = h.view.paint(&Default::default());
        px.pixels.iter().filter(|p| p.r() > 200 && p.g() > 200 && p.b() > 200).count()
    };
    let off = white_pixels(&mut h, false);
    let on = white_pixels(&mut h, true);
    assert!(on > off, "the unselected mask's outline must add white pixels: off {off}, on {on}");
}

/// #518: holding the brush still, however long, paints the same feathered spot as a quick press.
#[test]
fn holding_the_brush_still_does_not_harden_the_spot() {
    let mut h = detail("panel.masking");
    let r = h.request("ui.set", json!({"brushSize": 0.1, "brushFeather": 80.0, "brushFlow": 100.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, "tool.brush", json!({"new": true}));
    // a quick press at the left, a long stationary hold (120 frames, ~2 s) at the right
    brush_at(&mut h, 0.3, 0.5);
    let mut hold = vec![json!({"kind": "down", "x": 0.7, "y": 0.5})];
    hold.extend((0..120).map(|_| json!({"kind": "move", "x": 0.7, "y": 0.5})));
    hold.push(json!({"kind": "up", "x": 0.7, "y": 0.5}));
    pointer(&mut h, json!(hold));
    let d = develop(&h);
    let MaskShape::Brush { strokes } = &d.masks[0].components[0].shape else { panic!("brush") };
    assert_eq!(strokes.len(), 2, "{strokes:?}");
    assert_eq!(strokes[1].points.len(), 1, "a stationary hold records one sample: {:?}", strokes[1].points);
    // the same edge profile around both spots
    for dx in [0usize, 4, 6, 8] {
        let (quick, held) = (mask_coverage(&h, 0, 30 + dx, 50), mask_coverage(&h, 0, 70 + dx, 50));
        assert!((quick - held).abs() < 0.01, "{dx} px from the centre: quick {quick}, held {held}");
    }
    assert!(mask_coverage(&h, 0, 70 + 6, 50) < 0.9, "the edge stays feathered");
    h.settle(SETTLE);
}

/// A ⇧-click with the brush paints a straight line from where the last stroke ended (issue #106 of the Classic
/// fork), one undo step; a plain click only paints a dab where it lands.
#[test]
fn shift_click_paints_a_straight_line_from_the_last_stroke() {
    let mut h = detail("panel.masking");
    exec(&mut h, "tool.brush", json!({}));
    brush_at(&mut h, 0.2, 0.5);
    brush_at(&mut h, 0.8, 0.5);
    assert!(mask_coverage(&h, 0, 50, 50) < 0.01, "two plain clicks leave the space between them alone");
    let r = h.request("ui.pointer", json!({"events": [{"kind": "down", "x": 0.5, "y": 0.2}, {"kind": "up", "x": 0.5, "y": 0.2}], "shift": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    let d = develop(&h);
    let MaskShape::Brush { strokes } = &d.masks[0].components[0].shape else { panic!("brush") };
    assert_eq!(strokes.len(), 3, "{strokes:?}");
    assert_eq!(strokes[2].points.len(), 2, "from the last stroke's end to the click: {strokes:?}");
    for (x, y) in [(65, 35), (58, 27)] {
        assert!(mask_coverage(&h, 0, x, y) > 0.5, "the line from (0.8, 0.5) to (0.5, 0.2) passes ({x}, {y})");
    }
    assert!(mask_coverage(&h, 0, 35, 35) < 0.01, "and nowhere else");
    exec(&mut h, "edit.undo", json!({}));
    let d = develop(&h);
    let MaskShape::Brush { strokes } = &d.masks[0].components[0].shape else { panic!("brush") };
    assert_eq!(strokes.len(), 2, "one undo step takes the line back");
    h.settle(SETTLE);
}

#[test]
fn brush_strokes_carry_auto_mask() {
    let mut h = detail("panel.masking");
    let r = h.request("ui.set", json!({"brushAutoMask": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, "tool.brush", json!({}));
    assert_eq!(h.app.ui.tool, "brush");
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.3, "y": 0.5}, {"kind": "drag", "x": 0.4, "y": 0.5}, {"kind": "drag", "x": 0.5, "y": 0.5}, {"kind": "up", "x": 0.5, "y": 0.5}]),
    );
    let d = develop(&h);
    let MaskShape::Brush { strokes } = &d.masks[0].components[0].shape else { panic!("brush") };
    assert!(strokes[0].auto_mask && strokes[0].points.len() >= 2, "{strokes:?}");
    assert!(!strokes[0].erase);
    // holding ⌥ paints an erase stroke without switching the brush to Erase
    let r = h.request(
        "ui.pointer",
        json!({"events": [{"kind": "down", "x": 0.35, "y": 0.5}, {"kind": "drag", "x": 0.45, "y": 0.5}, {"kind": "up", "x": 0.45, "y": 0.5}], "alt": true}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    let d = develop(&h);
    let MaskShape::Brush { strokes } = &d.masks[0].components[0].shape else { panic!("brush") };
    assert_eq!(strokes.len(), 2, "{strokes:?}");
    assert!(strokes[1].erase, "⌥ erases");
    assert!(!h.app.ui.brush_erase, "the brush mode is unchanged");
    h.settle(SETTLE);
}

/// On a photo cropped to its middle half each way, the brush and Remove cursors are drawn at the radius
/// the render paints with, measured on the uncropped photo's long edge (#3957), not on the
/// cropped frame's.
#[test]
fn cursors_on_a_cropped_photo_are_the_size_the_render_paints() {
    // crop to the middle half each way, rest the pointer on the photo, and read the white circles drawn
    let measure = |h: &mut Headless| {
        exec(h, "crop.set", json!({"rect": [0.25, 0.25, 0.75, 0.75]}));
        h.settle(SETTLE);
        let img = h.app.widgets.iter().find(|(w, _)| w == "canvas:image").map(|(_, r)| *r).expect("the photo on screen");
        h.app.synthetic.push(egui::Event::PointerMoved(img.center()));
        h.step();
        h.step();
        let radii: Vec<f32> = h
            .view
            .painted_shapes()
            .iter()
            .filter_map(|s| match s {
                egui::epaint::Shape::Circle(c) if c.stroke.color == egui::Color32::WHITE => Some(c.radius),
                _ => None,
            })
            .collect();
        // the crop shows half of each edge: the uncropped long edge is twice the shown one
        (2.0 * img.width().max(img.height()), radii)
    };
    for panel in ["panel.masking", "panel.remove"] {
        let mut h = detail(panel);
        if panel == "panel.masking" {
            exec(&mut h, "tool.brush", json!({}));
        }
        let (long, radii) = measure(&mut h);
        let size = if panel == "panel.masking" { h.app.ui.brush_size } else { h.app.ui.remove_size };
        // (the Remove brush draws its outline 3 points outside its edge, `retouch::OUTLINE_GAP`)
        let want = size * long + if panel == "panel.remove" { 3.0 } else { 0.0 };
        assert!(radii.iter().any(|r| (r - want).abs() < 0.5), "{panel}: cursor radius {want} not among {radii:?}");
    }
    // the Lens Blur Focus brush on the Edit panel, whose strokes render the same way
    let mut h = detail("panel.masking");
    assert_eq!(h.request("ui.resize", json!({"width": 1200, "height": 1400}), T)["ok"], true);
    let r = h.request("ui.set", json!({"right": "edit", "openSections": ["lensBlur"], "histogram": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    click(&mut h, "check:lensBlur.enabled");
    click(&mut h, "button:lensBlurFocus");
    assert_eq!(h.app.ui.tool, "lensBlurFocus");
    let (long, radii) = measure(&mut h);
    let want = h.app.ui.brush_size * long;
    assert!(radii.iter().any(|r| (r - want).abs() < 0.5), "Lens Blur: cursor radius {want} not among {radii:?}");
}

#[test]
fn remove_spots_by_pointer_and_keyboard() {
    let mut h = detail("panel.remove");
    assert_eq!(h.app.ui.right, RightPanel::Remove);
    let spots = |h: &Headless| develop(h).spots;
    // paint a spot: it's added with the brush's size/feather/opacity and selected
    let r = h.request("ui.set", json!({"removeFeather": 30.0, "removeOpacity": 80.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    pointer(&mut h, json!([{"kind": "down", "x": 0.3, "y": 0.6}, {"kind": "up", "x": 0.3, "y": 0.6}]));
    assert_eq!(spots(&h).len(), 1);
    assert_eq!((spots(&h)[0].feather, spots(&h)[0].opacity), (30.0, 80.0));
    assert_eq!(h.app.session.active_spot, Some(0));
    // [ / ] resize the selected spot, Shift+[ / Shift+] feather it
    let s0 = spots(&h)[0].size;
    h.request("ui.key", json!({"key": "]"}), T);
    assert!(spots(&h)[0].size > s0 * 1.1, "{} vs {s0}", spots(&h)[0].size);
    h.request("ui.key", json!({"key": "["}), T);
    h.request("ui.key", json!({"key": "["}), T);
    assert!(spots(&h)[0].size < s0 * 0.9);
    h.request("ui.key", json!({"key": "[", "shift": true}), T);
    assert_eq!(spots(&h)[0].feather, 20.0);
    h.request("ui.key", json!({"key": "]", "shift": true}), T);
    assert_eq!(spots(&h)[0].feather, 30.0);
    // / picks another source (and leaves the filmstrip alone)
    let (src, film) = (spots(&h)[0].source_offset, h.app.ui.filmstrip);
    h.request("ui.key", json!({"key": "/"}), T);
    assert_ne!(spots(&h)[0].source_offset, src);
    assert_eq!(h.app.ui.filmstrip, film);
    // a second spot elsewhere; clicking the first one's pin selects it
    pointer(&mut h, json!([{"kind": "down", "x": 0.7, "y": 0.3}, {"kind": "up", "x": 0.7, "y": 0.3}]));
    assert_eq!((spots(&h).len(), h.app.session.active_spot), (2, Some(1)));
    pointer(&mut h, json!([{"kind": "down", "x": 0.3, "y": 0.6}, {"kind": "up", "x": 0.3, "y": 0.6}]));
    assert_eq!((spots(&h).len(), h.app.session.active_spot), (2, Some(0)));
    // drag its target: it moves, its source offset stays
    let src = spots(&h)[0].source_offset;
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.3, "y": 0.6}, {"kind": "drag", "x": 0.32, "y": 0.6}, {"kind": "drag", "x": 0.4, "y": 0.6}, {"kind": "up", "x": 0.4, "y": 0.6}]),
    );
    let sp = spots(&h)[0].clone();
    assert!((sp.points[0].x - 0.4).abs() < 0.01 && (sp.points[0].y - 0.6).abs() < 0.01, "{:?}", sp.points);
    assert_eq!(sp.source_offset, src);
    // drag its source to a fixed place
    let o = sp.source_offset.unwrap();
    let (sx, sy) = (sp.points[0].x + o.x, sp.points[0].y + o.y);
    pointer(
        &mut h,
        json!([{"kind": "down", "x": sx, "y": sy}, {"kind": "drag", "x": sx + 0.01, "y": sy}, {"kind": "drag", "x": 0.5, "y": 0.8}, {"kind": "up", "x": 0.5, "y": 0.8}]),
    );
    let sp = spots(&h)[0].clone();
    let o = sp.source_offset.unwrap();
    assert!((sp.points[0].x + o.x - 0.5).abs() < 0.01 && (sp.points[0].y + o.y - 0.8).abs() < 0.01, "{o:?}");
    // ⌫ deletes the selected spot, not the photo
    let photos = h.app.session.visible_cloned().len();
    h.request("ui.key", json!({"key": "delete"}), T);
    assert_eq!((spots(&h).len(), h.app.session.active_spot), (1, None));
    assert_eq!(h.app.session.visible_cloned().len(), photos);
    h.request("ui.key", json!({"key": "delete"}), T);
    assert_eq!(spots(&h).len(), 1, "nothing selected: nothing deleted");
    h.settle(SETTLE);
}

/// Masks list: double-click renames in place, the hover eye hides a mask, the overlay colour
/// cycles through the swatches.
#[test]
fn mask_list_rename_hide_and_overlay_colour() {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "linear"}));
    exec(&mut h, "mask.add", json!({"kind": "radial"}));
    h.settle(SETTLE);
    let first = develop(&h).masks[0].id;
    let r = h.request("ui.clickWidget", json!({"id": format!("mask:{first}"), "count": 2}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(Duration::from_secs(5));
    assert_eq!(h.app.ui.renaming_mask.as_ref().map(|r| r.0), Some(first), "double-click starts renaming");
    h.request("ui.key", json!({"key": "A", "cmd": true}), T);
    h.request("ui.text", json!({"text": "Sky"}), T);
    h.request("ui.key", json!({"key": "Enter"}), T);
    h.settle(Duration::from_secs(5));
    assert!(h.app.ui.renaming_mask.is_none());
    assert_eq!(develop(&h).masks[0].name, "Sky");
    // hover the row, then click its eye
    let r = h.request("ui.hoverWidget", json!({"id": format!("mask:{first}")}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(Duration::from_secs(5));
    let r = h.request("ui.clickWidget", json!({"id": format!("maskVisible:{first}")}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(!develop(&h).masks[0].visible);
    // overlay colour: no params = next swatch
    let before = h.app.ui.mask_overlay_color;
    exec(&mut h, "view.maskOverlayColor", json!({}));
    let all = crate::panels::masking::OVERLAY_COLORS;
    let i = all.iter().position(|c| *c == before).unwrap();
    assert_eq!(h.app.ui.mask_overlay_color, all[(i + 1) % all.len()]);
}

#[test]
fn command_drag_straightens_in_crop() {
    let mut h = detail("panel.crop");
    let tool = h.app.ui.tool.clone();
    let before = develop(&h).crop.geometry.angle;
    let r = h.request(
        "ui.pointer",
        json!({"events": [{"kind": "down", "x": 0.3, "y": 0.5}, {"kind": "drag", "x": 0.45, "y": 0.51}, {"kind": "drag", "x": 0.6, "y": 0.53}, {"kind": "up", "x": 0.6, "y": 0.53}], "cmd": true}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    let angle = develop(&h).crop.geometry.angle;
    assert!(angle != before && (1.0..15.0).contains(&angle.abs()), "a slightly tilted line straightens: {angle}");
    assert_eq!(h.app.ui.tool, tool, "the crop tool stays active");
    assert!(h.app.gesture.is_none());
    h.settle(SETTLE);
}

#[test]
fn crop_drag_activates_the_remembered_ratio_and_undo_restores_the_photo() {
    let mut h = detail("panel.crop");
    h.app.ui.crop_default_aspect = Some(json!([1, 1]));
    h.settle(SETTLE);
    let before = develop(&h);
    let undo = h.app.session.undo.len();
    assert!(before.crop.aspect.is_none());
    let r = h.request(
        "ui.pointer",
        json!({"events": [
            {"kind": "down", "x": 0.995, "y": 0.995},
            {"kind": "drag", "x": 0.85, "y": 0.85},
            {"kind": "drag", "x": 0.75, "y": 0.75},
            {"kind": "up", "x": 0.75, "y": 0.75}
        ]}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(develop(&h).crop.aspect, Some((100, 100)));
    assert_eq!(h.app.session.undo.len(), undo + 1);
    exec(&mut h, "edit.undo", json!({}));
    assert_eq!(develop(&h), before);
}

/// Issue #991: with no aspect ever chosen, a crop starts locked to the photo's own shape (Lightroom's
/// default), so a handle drag keeps the proportions; after the Lock is switched off once, the next
/// photo's crop starts free again.
#[test]
fn a_fresh_crop_starts_locked_to_original_until_the_lock_is_switched_off() {
    let mut h = detail("panel.crop");
    h.app.ui.crop_default_aspect = None;
    h.settle(SETTLE);
    let before = develop(&h);
    assert!(before.crop.aspect.is_none());
    let p = h.app.session.catalog.photo(h.app.session.active().unwrap()).unwrap().clone();
    let own = (p.width * 100, p.height * 100);
    assert_eq!(h.app.crop_tool_aspect(), Some(own), "the Lock shows engaged on an untouched photo");
    let drag = json!({"events": [
        {"kind": "down", "x": 0.995, "y": 0.995},
        {"kind": "drag", "x": 0.85, "y": 0.85},
        {"kind": "drag", "x": 0.75, "y": 0.75},
        {"kind": "up", "x": 0.75, "y": 0.75}
    ]});
    let r = h.request("ui.pointer", drag.clone(), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(develop(&h).crop.aspect, Some(own), "the drag kept the photo's proportions");
    assert_eq!(h.app.ui.crop_default_aspect, None, "nothing was chosen explicitly");
    exec(&mut h, "edit.undo", json!({}));
    assert_eq!(develop(&h), before);
    // Lock off once: remembered as free, and from then on the same drag crops without a ratio
    let mut h = detail("panel.crop");
    h.app.ui.crop_default_aspect = None;
    h.settle(SETTLE);
    h.app.run("crop.aspect", json!({"aspect": "toggle"})).unwrap();
    h.settle(SETTLE);
    assert_eq!(h.app.ui.crop_default_aspect, Some(json!("free")));
    assert_eq!(h.app.crop_tool_aspect(), None);
    let before = develop(&h);
    // a rotating drag outside the box (any crop drag starts cropping); the release on its own
    for events in [
        json!([{"kind": "down", "x": -0.05, "y": 0.2}, {"kind": "drag", "x": -0.05, "y": 0.25}, {"kind": "drag", "x": -0.05, "y": 0.3}]),
        json!([{"kind": "up", "x": -0.05, "y": 0.3}]),
    ] {
        let r = h.request("ui.pointer", json!({ "events": events }), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
    }
    assert_ne!(develop(&h).crop, before.crop, "the drag cropped");
    assert_eq!(develop(&h).crop.aspect, None, "and left the ratio free");
    let _ = drag;
}

/// A remembered ratio the crop command refuses (a hand-edited settings file) is forgotten, and the
/// drag still crops: it must not block every crop of an untouched photo.
#[test]
fn a_bad_remembered_ratio_is_dropped_and_the_drag_still_crops() {
    let mut h = detail("panel.crop");
    h.app.ui.crop_default_aspect = Some(json!([0, -3]));
    h.settle(SETTLE);
    let before = develop(&h);
    // a rotating drag outside the box (any crop drag starts cropping); the release on its own
    for events in [
        json!([{"kind": "down", "x": -0.05, "y": 0.2}, {"kind": "drag", "x": -0.05, "y": 0.25}, {"kind": "drag", "x": -0.05, "y": 0.3}]),
        json!([{"kind": "up", "x": -0.05, "y": 0.3}]),
    ] {
        let r = h.request("ui.pointer", json!({ "events": events }), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
    }
    assert_eq!(h.app.ui.crop_default_aspect, None, "the bad value is forgotten");
    assert_ne!(develop(&h).crop, before.crop, "the drag cropped");
    assert_eq!(develop(&h).crop.aspect, None);
}

#[test]
fn double_click_in_crop_box_applies_the_crop() {
    let mut h = detail("panel.crop");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.right, crate::state::RightPanel::Crop);
    let c = h.app.image_rect.expect("image on screen").center();
    let r = h.request("ui.click", json!({"x": c.x, "y": c.y, "count": 2}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.right, crate::state::RightPanel::Edit, "double-click leaves the crop tool");
}

#[test]
fn option_digit_toggles_keyword_from_set() {
    let mut h = detail("panel.keywords");
    exec(&mut h, "photo.setMeta", json!({"addKeywords": ["alpha"]}));
    exec(&mut h, "photo.setMeta", json!({"removeKeywords": ["alpha"]}));
    let has = |h: &Headless| develop_photo_keywords(h).iter().any(|k| k == "alpha");
    assert!(!has(&h));
    let r = h.request("ui.key", json!({"key": "1", "alt": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(has(&h), "⌥1 adds the first recent keyword");
    let r = h.request("ui.clickWidget", json!({"id": "kwSet:1"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(!has(&h), "its button removes it again");
    h.settle(SETTLE);
}

fn develop_photo_keywords(h: &Headless) -> Vec<String> {
    let id = h.app.session.active().expect("active photo");
    h.app.session.catalog.photo(id).unwrap().meta.keywords.clone()
}

#[test]
fn smart_album_rule_editor_creates_and_edits() {
    let mut h = detail("panel.edit");
    exec(&mut h, "dialog.smartAlbum", json!({"name": "Keepers"}));
    // the editor starts with Rating ≥ 3; "+" adds a second rule
    let r = h.request("ui.clickWidget", json!({"id": "button:ruleAdd-rules-0"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let Some(crate::state::Dialog::SmartRules { rules, .. }) = &mut h.app.ui.dialog else { panic!("no rule editor") };
    assert_eq!(rules.rules.len(), 2);
    rules.rules[1] = serde_json::from_value(json!({"field": "flag", "op": "isNot", "value": "reject"})).unwrap();
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    let a = h.app.session.catalog.albums().find(|a| a.name == "Keepers").expect("album").clone();
    let n = h.app.session.catalog.photos().filter(|p| !p.deleted && p.rating >= 3 && p.flag != lightcraft_catalog::Flag::Reject).count();
    assert_eq!(h.app.session.catalog.album_count(a.id), n);
    // edit: back to one rule
    exec(&mut h, "dialog.smartAlbum", json!({"id": a.id.0}));
    let r = h.request("ui.clickWidget", json!({"id": "button:ruleRemove-rules-1"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    let n3 = h.app.session.catalog.photos().filter(|p| !p.deleted && p.rating >= 3).count();
    assert_eq!(h.app.session.catalog.album_count(a.id), n3);
    h.settle(SETTLE);
}

/// Given the rule editor, the field menu shows the top-level fields and one submenu per group;
/// picking a field from a submenu changes the rule and gives it an operator of that field.
#[test]
fn smart_album_field_menu_groups_fields_in_submenus() {
    // (a window tall enough for the whole field menu below the rule's field button)
    let services = Services { png: None, ..Default::default() };
    let mut h = detail_sized(LightcraftApp::new(lightcraft_engine::Session::with_demo(), services), "panel.edit", [1200.0, 900.0]);
    exec(&mut h, "dialog.smartAlbum", json!({"name": "Grouped"}));
    let has = |h: &Headless, id: &str| h.app.widgets.iter().any(|(w, _)| w == id);
    let r = h.request("ui.clickWidget", json!({"id": "ruleField:rules-0"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(has(&h, "ruleFieldItem:rating:rules-0"), "top-level fields are in the menu itself");
    for (group, _) in lightcraft_catalog::rules::FIELD_GROUPS {
        assert!(has(&h, &format!("ruleFieldGroup:{group}:rules-0")), "no {group} submenu");
    }
    assert!(!has(&h, "ruleFieldItem:filePath:rules-0"), "grouped fields wait in their submenu");
    // clicking a group row (a touch, or a click faster than hover) opens it, not closes the menu
    let r = h.request("ui.clickWidget", json!({"id": "ruleFieldGroup:File:rules-0"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "ruleFieldItem:filePath:rules-0"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let Some(crate::state::Dialog::SmartRules { rules, .. }) = &h.app.ui.dialog else { panic!("no rule editor") };
    let Rule::Field { field, op, .. } = &rules.rules[0] else { panic!("not a field rule") };
    assert_eq!((field.as_str(), op.as_str()), ("filePath", "contains"), "Rating's ≥ isn't a text operator");
    assert!(!has(&h, "ruleFieldItem:rating:rules-0") && !has(&h, "ruleFieldItem:filePath:rules-0"), "picking a field closes the menu");
}

/// A yes/no rule whose value isn't yes or no (written by an agent or an older version) stays as
/// it is in the editor: the dialog shows the problem and OK doesn't quietly save it as Yes.
#[test]
fn smart_album_editor_keeps_an_unreadable_yes_no_value() {
    let mut h = detail("panel.edit");
    exec(&mut h, "dialog.smartAlbum", json!({"name": "Odd"}));
    let Some(crate::state::Dialog::SmartRules { rules, .. }) = &mut h.app.ui.dialog else { panic!("no rule editor") };
    rules.rules[0] = serde_json::from_value(json!({"field": "edited", "op": "is", "value": "maybe"})).unwrap();
    h.settle(SETTLE);
    let Some(crate::state::Dialog::SmartRules { rules, .. }) = &h.app.ui.dialog else { panic!("no rule editor") };
    let Rule::Field { value, .. } = &rules.rules[0] else { panic!("not a field rule") };
    assert_eq!(value, &json!("maybe"), "drawing the editor doesn't rewrite the value");
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert!(h.app.session.catalog.albums().all(|a| a.name != "Odd"), "OK refuses it: {r}");
}

/// The rule editor marks each rule that can't mean anything, inside groups too, and keeps OK
/// disabled until they are fixed; the control channel's confirm is refused the same way.
#[test]
fn smart_album_editor_marks_bad_rules_and_blocks_ok() {
    let mut h = detail("panel.edit");
    exec(&mut h, "dialog.smartAlbum", json!({"name": "Checked"}));
    let set = |h: &mut Headless, rules: serde_json::Value| {
        let Some(crate::state::Dialog::SmartRules { rules: r, .. }) = &mut h.app.ui.dialog else { panic!("no rule editor") };
        *r = serde_json::from_value(json!({"rules": rules})).unwrap();
        h.settle(SETTLE);
    };
    let has = |h: &Headless, id: &str| h.app.widgets.iter().any(|(w, _)| w == id);
    set(
        &mut h,
        json!([
            {"field": "rating", "op": "gte", "value": 3},
            {"field": "captureDate", "op": "is", "value": "banana"},
            {"group": {"match": "any", "rules": [{"field": "iso", "op": "is", "value": 100}, {"field": "rating", "op": "is", "value": 9}]}}
        ]),
    );
    assert!(!has(&h, "ruleProblem:rules-0"), "a good rule isn't marked");
    assert!(has(&h, "ruleProblem:rules-1"), "the bad date is marked");
    assert!(has(&h, "ruleProblem:rules-2-1") && !has(&h, "ruleProblem:rules-2-0"), "inside a group, the bad rule itself");
    let Some(crate::state::Dialog::SmartRules { rules, .. }) = &h.app.ui.dialog else { panic!("no rule editor") };
    assert!(serde_json::to_string(rules).unwrap().contains(r#""value":9"#), "drawing doesn't clamp the rating to 5");
    let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.session.catalog.albums().all(|a| a.name != "Checked"), "OK is disabled");
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert!(h.app.session.catalog.albums().all(|a| a.name != "Checked"), "confirm refuses too: {r}");
    assert!(h.app.ui.dialog.is_some(), "and the dialog stays open with the rules");
    // fixed, the marks go and OK saves
    set(&mut h, json!([{"field": "rating", "op": "gte", "value": 3}, {"field": "captureDate", "op": "is", "value": "2026"}]));
    assert!(!h.app.widgets.iter().any(|(w, _)| w.starts_with("ruleProblem:")));
    let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.session.catalog.albums().any(|a| a.name == "Checked"));
}

/// An Album rule picks its album from a list of the albums and smart albums, not by typing an id.
#[test]
fn smart_album_editor_picks_an_album_from_a_list() {
    let mut h = detail("panel.edit");
    let trip = exec(&mut h, "album.create", json!({"name": "Trip", "addSelected": false}))["id"].as_u64().unwrap();
    let smart = exec(&mut h, "album.createSmart", json!({"name": "Fives", "rules": {"rating": 5}}))["id"].as_u64().unwrap();
    exec(&mut h, "dialog.smartAlbum", json!({"name": "In Trip"}));
    let Some(crate::state::Dialog::SmartRules { rules, .. }) = &mut h.app.ui.dialog else { panic!("no rule editor") };
    rules.rules[0] = serde_json::from_value(json!({"field": "album", "op": "is", "value": 0})).unwrap();
    h.settle(SETTLE);
    assert!(h.app.widgets.iter().any(|(w, _)| w == "ruleProblem:rules-0"), "no album chosen yet");
    let r = h.request("ui.clickWidget", json!({"id": "albumPicker:rules-0"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let has = |h: &Headless, id: String| h.app.widgets.iter().any(|(w, _)| *w == id);
    assert!(has(&h, format!("albumPickerItem:{trip}:rules-0")), "plain albums are offered");
    assert!(has(&h, format!("albumPickerItem:{smart}:rules-0")), "smart albums too");
    let r = h.request("ui.clickWidget", json!({"id": format!("albumPickerItem:{trip}:rules-0")}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let Some(crate::state::Dialog::SmartRules { rules, .. }) = &h.app.ui.dialog else { panic!("no rule editor") };
    let Rule::Field { value, .. } = &rules.rules[0] else { panic!("not a field rule") };
    assert_eq!(value, &json!(trip));
    assert!(!h.app.widgets.iter().any(|(w, _)| w == "ruleProblem:rules-0"));
}

/// Drawing the editor never changes a rule: values it can't show as they are (in the last 0 days,
/// 20,000 days, a plain number of days, a "between" that isn't a pair) stay as stored, and the
/// ones the check refuses are marked.
#[test]
fn smart_album_editor_never_rewrites_what_it_draws() {
    let mut h = detail("panel.edit");
    exec(&mut h, "dialog.smartAlbum", json!({"name": "Odd"}));
    let rules = json!({"rules": [
        {"field": "captureDate", "op": "inLast", "value": {"n": 0, "unit": "days"}},
        {"field": "captureDate", "op": "inLast", "value": {"n": 20000, "unit": "Days"}},
        {"field": "captureDate", "op": "notInLast", "value": 7},
        {"field": "captureDate", "op": "between", "value": "2026"},
        {"field": "iso", "op": "between", "value": [100]}
    ]});
    let Some(crate::state::Dialog::SmartRules { rules: r, .. }) = &mut h.app.ui.dialog else { panic!("no rule editor") };
    *r = serde_json::from_value(rules.clone()).unwrap();
    h.settle(SETTLE);
    let Some(crate::state::Dialog::SmartRules { rules: r, .. }) = &h.app.ui.dialog else { panic!("no rule editor") };
    assert_eq!(serde_json::to_value(r).unwrap()["rules"], rules["rules"], "unchanged by drawing");
    let marked: Vec<&str> = h.app.widgets.iter().filter_map(|(w, _)| w.strip_prefix("ruleProblem:")).collect();
    assert_eq!(marked, ["rules-0", "rules-3", "rules-4"], "0 days and the half-made betweens");
}

/// Editing an album with rules that need fixing changes nothing, not even its name.
#[test]
fn smart_album_edit_with_bad_rules_keeps_the_name() {
    let mut h = detail("panel.edit");
    let id = exec(&mut h, "album.createSmart", json!({"name": "Keep", "rules": {"rating": 3}}))["id"].as_u64().unwrap();
    exec(&mut h, "dialog.smartAlbum", json!({"id": id}));
    let Some(crate::state::Dialog::SmartRules { name, rules, .. }) = &mut h.app.ui.dialog else { panic!("no rule editor") };
    *name = "Renamed".into();
    *rules = serde_json::from_value(json!({"rules": [{"field": "captureDate", "op": "is", "value": "banana"}]})).unwrap();
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let _ = h.request("ui.dialog.confirm", json!({}), T);
    let album = h.app.session.catalog.album(lightcraft_catalog::AlbumId(id)).expect("album");
    assert_eq!(album.name, "Keep", "neither OK nor confirm renamed it");
    // fixed: OK renames it and sets the rules in one undo step
    let Some(crate::state::Dialog::SmartRules { rules, .. }) = &mut h.app.ui.dialog else { panic!("the editor stays open") };
    *rules = serde_json::from_value(json!({"rules": [{"field": "captureDate", "op": "is", "value": "2026"}]})).unwrap();
    h.settle(SETTLE);
    let undo = h.app.session.undo.len();
    let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let album = h.app.session.catalog.album(lightcraft_catalog::AlbumId(id)).expect("album");
    assert_eq!((album.name.as_str(), h.app.session.undo.len()), ("Renamed", undo + 1));
    exec(&mut h, "edit.undo", json!({}));
    let album = h.app.session.catalog.album(lightcraft_catalog::AlbumId(id)).expect("album");
    assert_eq!(album.name, "Keep", "one undo takes back the name with the rules");
    assert!(album.smart.as_ref().is_some_and(|f| f.rule_set.is_none()));
}

/// The sidebar marks a smart album whose rules no longer check, so it can be fixed.
#[test]
fn sidebar_marks_smart_albums_with_problems() {
    let mut h = detail("panel.edit");
    let trip = exec(&mut h, "album.create", json!({"name": "Trip", "addSelected": false}))["id"].as_u64().unwrap();
    let rules = json!({"ruleSet": {"rules": [{"field": "album", "op": "is", "value": trip}]}});
    let id = exec(&mut h, "album.createSmart", json!({"name": "In Trip", "rules": rules}))["id"].as_u64().unwrap();
    let r = h.request("ui.set", json!({"view": "photoGrid", "leftPanel": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.widgets.iter().any(|(w, _)| *w == format!("source:album:{id}")), "the album's row is on screen");
    let marked = |h: &Headless| h.app.widgets.iter().any(|(w, _)| *w == format!("albumProblem:{id}"));
    assert!(!marked(&h));
    exec(&mut h, "album.delete", json!({"id": trip}));
    h.settle(SETTLE);
    assert!(marked(&h), "its album is gone");
}

/// Editing "Excluded Photos" while "Travel" tests it: the list shows the album itself and Travel
/// greyed (testing Travel would loop back), and a rule set to Travel by other means is marked.
#[test]
fn smart_album_editor_keeps_albums_from_including_themselves() {
    let mut h = detail("panel.edit");
    let trip = exec(&mut h, "album.create", json!({"name": "Trip", "addSelected": false}))["id"].as_u64().unwrap();
    let excluded = exec(&mut h, "album.createSmart", json!({"name": "Excluded Photos", "rules": {"rating": 1}}))["id"].as_u64().unwrap();
    let rules = json!({"ruleSet": {"rules": [{"field": "album", "op": "isNot", "value": excluded}]}});
    let travel = exec(&mut h, "album.createSmart", json!({"name": "Travel", "rules": rules}))["id"].as_u64().unwrap();
    exec(&mut h, "dialog.smartAlbum", json!({"id": excluded}));
    let set = |h: &mut Headless, value: serde_json::Value| {
        let Some(crate::state::Dialog::SmartRules { rules, .. }) = &mut h.app.ui.dialog else { panic!("no rule editor") };
        rules.rules = vec![serde_json::from_value(json!({"field": "album", "op": "is", "value": value})).unwrap()];
        h.settle(SETTLE);
    };
    set(&mut h, json!(null));
    let r = h.request("ui.clickWidget", json!({"id": "albumPicker:rules-0"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let has = |h: &Headless, id: String| h.app.widgets.iter().any(|(w, _)| *w == id);
    assert!(has(&h, format!("albumPickerItem:{trip}:rules-0")));
    // itself and an album that tests it are shown, greyed: clicking them picks nothing
    for blocked in [excluded, travel] {
        let r = h.request("ui.clickWidget", json!({"id": format!("albumPickerItem:{blocked}:rules-0")}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        let Some(crate::state::Dialog::SmartRules { rules, .. }) = &h.app.ui.dialog else { panic!("no rule editor") };
        assert!(matches!(&rules.rules[0], Rule::Field { value, .. } if value.is_null()), "{blocked} wasn't picked");
    }
    let _ = h.request("ui.key", json!({"key": "Escape"}), T);
    h.settle(SETTLE);
    set(&mut h, json!(travel));
    assert!(has(&h, "ruleProblem:rules-0".to_string()), "a loop is marked");
}

#[test]
fn g_toggles_grids_and_shift_g_starts_guided_upright() {
    let mut h = detail("panel.edit");
    let key = |h: &mut Headless, shift: bool| {
        let r = h.request("ui.key", json!({"key": "g", "shift": shift}), T);
        assert_eq!(r["ok"], true, "{r}");
    };
    key(&mut h, false);
    assert_eq!(h.app.ui.view, crate::state::ViewMode::PhotoGrid);
    key(&mut h, false);
    assert_eq!(h.app.ui.view, crate::state::ViewMode::SquareGrid);
    key(&mut h, false);
    assert_eq!(h.app.ui.view, crate::state::ViewMode::PhotoGrid);
    key(&mut h, true);
    assert_eq!((h.app.ui.view, h.app.ui.right, h.app.ui.tool.as_str()), (crate::state::ViewMode::Detail, RightPanel::Crop, "guidedUpright"));
    assert_eq!(develop(&h).geometry.upright, lightcraft_develop::Upright::Guided);
    h.settle(SETTLE);
}

#[test]
fn luminance_range_drag_keeps_the_grabbed_handle() {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "luminanceRange", "lo": 0.2, "hi": 0.8}));
    h.settle(SETTLE);
    let original = develop(&h);
    for (start, dx, steps) in [(0.2, 180.0, 10), (0.8, -180.0, 10), (0.2, 120.0, 1), (0.8, -120.0, 1)] {
        let undo0 = h.app.session.undo.len();
        let r = h.request("ui.dragWidget", json!({"id": "lumRange:0", "fx": start, "fy": 0.5, "dx": dx, "steps": steps}), T);
        assert_eq!(r["ok"], true, "{r}");
        let d = develop(&h);
        let MaskShape::LuminanceRange { lo, hi, .. } = &d.masks[0].components[0].shape else { panic!() };
        if start < 0.5 {
            assert_eq!(*hi, 0.8, "dragging low must leave high fixed, including past high");
            assert!(*lo > 0.6 && *lo < *hi, "{lo}..{hi}");
        } else {
            assert_eq!(*lo, 0.2, "dragging high must leave low fixed, including past low");
            assert!(*hi < 0.4 && *hi > *lo, "{lo}..{hi}");
        }
        assert_eq!(h.app.session.undo.len(), undo0 + 1);
        exec(&mut h, "edit.undo", json!({}));
        assert_eq!(develop(&h), original);
    }
}

#[test]
fn luminance_range_controls_and_map() {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "luminanceRange", "lo": 0.6, "hi": 1.0}));
    h.settle(SETTLE);
    let lum = |h: &Headless| match &develop(h).masks[0].components[0].shape {
        MaskShape::LuminanceRange { lo, hi, lo_feather, .. } => (*lo, *hi, *lo_feather),
        s => panic!("{s:?}"),
    };
    let undo0 = h.app.session.undo.len();
    // drag the high handle from the right end to 80 %
    let r = h.request("ui.dragWidget", json!({"id": "lumRange:0", "fx": 1.0, "fy": 0.5, "dx": -48.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    let (lo, hi, _) = lum(&h);
    assert_eq!(lo, 0.6, "the nearer handle moves");
    assert!(hi < 0.9 && hi > 0.6, "{hi}");
    assert_eq!(h.app.session.undo.len(), undo0 + 1, "one undo step per drag");
    // Show Luminance Map: black-and-white overlay, and back
    let r = h.request("ui.clickWidget", json!({"id": "check:lumMap0"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.ui.mask_overlay && h.app.ui.mask_overlay_mode == "colorOnBw");
    let r = h.request("ui.clickWidget", json!({"id": "check:lumMap0"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_ne!(h.app.ui.mask_overlay_mode, "colorOnBw");
    h.settle(SETTLE);
}

#[test]
fn b_adds_to_quick_collection_in_the_grid_and_brushes_in_edit() {
    let mut h = detail("panel.edit");
    // in the loupe B is the masking brush
    let r = h.request("ui.key", json!({"key": "b"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.tool, "brush");
    assert!(h.app.session.catalog.quick_collection().is_none());
    // in the grid it adds the selection to the Quick Collection
    exec(&mut h, "view.photoGrid", json!({}));
    let r = h.request("ui.key", json!({"key": "b"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let q = h.app.session.catalog.quick_collection().expect("quick collection");
    assert_eq!(h.app.session.catalog.album_count(q), 1);
    h.settle(SETTLE);
}

#[test]
fn local_folder_tree_expands_and_browses() {
    let base = std::env::temp_dir().join(format!("lc-ui-tree-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("Trip/Day 1")).unwrap();
    std::fs::create_dir_all(base.join(".hidden")).unwrap();
    let mut h = detail("panel.edit");
    exec(&mut h, "view.leftPanel", json!({"show": true}));
    h.hide_home_above(&base);
    exec(&mut h, "local.addRoot", json!({"path": base.to_string_lossy()}));
    exec(&mut h, "library.browse", json!({"path": base.to_string_lossy()}));
    h.settle(SETTLE);
    let base_s = base.to_string_lossy().to_string();
    let r = h.request("ui.clickWidget", json!({"id": format!("folderToggle:{base_s}")}), T);
    assert_eq!(r["ok"], true, "{r}");
    let trip = base.join("Trip").to_string_lossy().to_string();
    // the folder listing can land a few frames later on a loaded machine (FreeBSD CI): wait for the row
    let row = format!("source:local:{trip}");
    h.step_until(SETTLE, |h| h.app.widgets.iter().any(|(w, _)| *w == row));
    let r = h.request("ui.clickWidget", json!({"id": format!("source:local:{trip}")}), T);
    assert_eq!(r["ok"], true, "the subfolder is listed: {r}");
    assert_eq!(h.app.session.browse.as_ref().map(|b| b.path.clone()), Some(trip.clone()), "clicking it browses it");
    let hidden = base.join(".hidden").to_string_lossy().to_string();
    let r = h.request("ui.clickWidget", json!({"id": format!("source:local:{hidden}")}), T);
    assert_ne!(r["ok"], true, "hidden folders are not listed");
    let _ = std::fs::remove_dir_all(&base);
    h.settle(SETTLE);
}

/// A folder listed twice in Local (Pictures as a place of its own and again inside Home) opens
/// and closes on each row by itself: both copies of its triangle used to share one egui id, so
/// the copy drawn later took the clicks of the one drawn first (issue #1093).
#[test]
fn local_folder_listed_twice_opens_and_closes_each_row() {
    let base = std::env::temp_dir().join(format!("lc-ui-twice-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let inner = base.join("Inner");
    std::fs::create_dir_all(inner.join("Sub")).unwrap();
    // no built-in places (Home, Pictures…): a machine with many pushed the rows clicked below off the sidebar
    let services = Services { png: None, local_places: Some(vec![]), ..Default::default() };
    let mut h = detail_with_app(LightcraftApp::new(lightcraft_engine::Session::with_demo(), services), "panel.edit");
    exec(&mut h, "view.leftPanel", json!({"show": true}));
    let (base_s, inner_s) = (base.to_string_lossy().to_string(), inner.to_string_lossy().to_string());
    let sub = inner.join("Sub").to_string_lossy().to_string();
    exec(&mut h, "local.addRoot", json!({"path": base_s}));
    exec(&mut h, "local.addRoot", json!({"path": inner_s}));
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": format!("folderToggle:{base_s}")}), T);
    assert_eq!(r["ok"], true, "{r}");
    let toggle = format!("folderToggle:{inner_s}");
    h.step_until(SETTLE, |h| h.app.widgets.iter().filter(|(w, _)| *w == toggle).count() == 2);
    let rows = |h: &Headless, id: &str| h.app.widgets.iter().filter(|(w, _)| w == id).count();
    assert_eq!(rows(&h, &toggle), 2, "Inner is listed inside the base folder and as a place of its own");
    let sub_row = format!("source:local:{sub}");
    assert_eq!(rows(&h, &sub_row), 0);
    // each copy's triangle opens that copy only, and closes it again
    for copy in 0..2 {
        let at = h.app.widgets.iter().filter(|(w, _)| *w == toggle).nth(copy).map(|(_, r)| r.center()).unwrap();
        let r = h.request("ui.click", json!({"x": at.x, "y": at.y}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step_until(SETTLE, |h| h.app.widgets.iter().any(|(w, _)| *w == sub_row));
        assert_eq!(rows(&h, &sub_row), 1, "copy {copy} opens, the other stays closed");
        let at = h.app.widgets.iter().filter(|(w, _)| *w == toggle).nth(copy).map(|(_, r)| r.center()).unwrap();
        let r = h.request("ui.click", json!({"x": at.x, "y": at.y}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        assert_eq!(rows(&h, &sub_row), 0, "copy {copy} closes again");
    }
    let _ = std::fs::remove_dir_all(&base);
    h.settle(SETTLE);
}

#[test]
fn geometry_slider_drag_marks_the_grid() {
    let mut h = detail("panel.crop");
    let spec = lightcraft_develop::controls::find("geometry.vertical").unwrap();
    let start = crate::widgets::SliderOut { drag_started: true, ..Default::default() };
    crate::panels::edit::apply_slider_out(&mut h.app, spec, start, |_, _| Ok(serde_json::Value::Null));
    assert_eq!(h.app.ui.dragging_control.as_deref(), Some("geometry.vertical"));
    h.step();
    let stop = crate::widgets::SliderOut { drag_stopped: true, ..Default::default() };
    crate::panels::edit::apply_slider_out(&mut h.app, spec, stop, |_, _| Ok(serde_json::Value::Null));
    assert!(h.app.ui.dragging_control.is_none());
    h.settle(SETTLE);
}

#[test]
fn edit_in_external_editor_opens_the_copy() {
    let dir = std::env::temp_dir().join(format!("lc-ui-ext-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let opened: std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>> = Default::default();
    let o = opened.clone();
    let services = Services {
        png: None,
        open_with: Some(Box::new(move |path: &str, app: &str| {
            o.lock().unwrap().push((path.to_string(), app.to_string()));
            Ok(())
        })),
        ..Default::default()
    };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo().with_fs(), services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.ui.settings.external_editor = "PhotoCraft".into();
    let r = h.request("engine.execute", json!({"command": "photo.editInExternal", "params": {"dir": dir.to_string_lossy()}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let calls = opened.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].0.ends_with("-Edit.tif") && std::path::Path::new(&calls[0].0).exists(), "{calls:?}");
    assert_eq!(calls[0].1, "PhotoCraft");
    let _ = std::fs::remove_dir_all(&dir);
    h.settle(SETTLE);
}

/// An editor that won't open the copy: the copy is in the library already, so the command succeeds
/// with `failed` set and a toast saying why, instead of an error a script would retry (and make
/// another copy each time).
#[test]
fn edit_in_reports_an_editor_that_wont_open_without_failing() {
    let dir = std::env::temp_dir().join(format!("lc-ui-ext-fail-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let services = Services { png: None, open_with: Some(Box::new(|_: &str, _: &str| Err("the editor quit".into()))), ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo().with_fs(), services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.ui.settings.external_editor = "PhotoCraft".into();
    let n = h.app.session.catalog.len();
    let r = h.request("engine.execute", json!({"command": "photo.editInExternal", "params": {"dir": dir.to_string_lossy()}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["failed"], "the editor quit", "{r}");
    assert_eq!(h.app.session.catalog.len(), n + 1, "the copy stays in the library");
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert!(toast.contains("the editor quit"), "{toast}");
    let _ = std::fs::remove_dir_all(&dir);
    h.settle(SETTLE);
}

/// Issue #6116: one photo got its copy and the next failed. The copy made is opened, and the toast is an error that
/// says why a photo got none, instead of nothing opening.
#[test]
fn edit_in_opens_the_copies_made_and_says_which_photos_got_none() {
    let dir = std::env::temp_dir().join(format!("lc-ui-ext-partial-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let img = lightcraft_raster::Rgba8 { width: 32, height: 24, data: vec![[90, 120, 150, 255]; 32 * 24] };
    let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(dir.join("a.png"), png).unwrap();
    let opened: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
    let o = opened.clone();
    let services = Services {
        png: None,
        open_with: Some(Box::new(move |path: &str, _: &str| {
            o.lock().unwrap().push(path.to_string());
            Ok(())
        })),
        ..Default::default()
    };
    let store = super::unsaved::Flaky::default();
    let mut session = lightcraft_engine::Session::new().with_fs();
    let stores = lightcraft_engine::library::LibraryStores {
        dir: "flaky".into(),
        catalog: Box::new(store.clone()),
        files: Box::new(lightcraft_catalog::MemStore::new()),
        on_disk: false,
    };
    session.open_library_in(stores, true).unwrap();
    let app = LightcraftApp::new(session, services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.ui.settings.external_editor = "PhotoCraft".into();
    let demo = h.app.session.catalog.photos().next().expect("a demo photo").id.0;
    exec(&mut h, "library.import", json!({"paths": [dir.join("a.png").to_string_lossy()]}));
    let file = h.app.session.catalog.photos().find(|p| p.file_name == "a.png").expect("imported").id.0;
    // no `dir`: the demo photo has no folder for its copy
    let r = exec(&mut h, "photo.editInExternal", json!({"ids": [file, demo]}));
    let why = r["notMade"][0]["error"].as_str().expect("the photo without a copy says why").to_string();
    let calls = opened.lock().unwrap().clone();
    assert!(calls.len() == 1 && std::path::Path::new(&calls[0]).exists(), "the copy made is opened: {calls:?}");
    let (text, until, _) = h.app.ui.toast.clone().expect("a toast");
    assert!(text.contains(&why), "{text}");
    assert!(until - h.app.tick_now() > crate::TOAST_SECONDS, "an error toast: it stays to be read ({})", until - h.app.tick_now());

    // the library can't be saved either: the new copy is still opened, and the toast says both
    store.fail.store(true, std::sync::atomic::Ordering::SeqCst);
    let r = exec(&mut h, "photo.editInExternal", json!({"ids": [file, demo], "bitDepth": 8}));
    let calls = opened.lock().unwrap().clone();
    assert!(calls.len() == 2 && calls[1] != calls[0] && std::path::Path::new(&calls[1]).exists(), "{calls:?}");
    let (why, unsaved) = (r["notMade"][0]["error"].as_str().unwrap(), r["notSaved"].as_str().expect("the save's error"));
    let (text, until, _) = h.app.ui.toast.clone().expect("a toast");
    assert!(text.contains(why) && text.contains(unsaved), "{text}");
    // saving works again: the save's part goes, and why photos got no copy stays as long as it would have
    store.fail.store(false, std::sync::atomic::Ordering::SeqCst);
    exec(&mut h, "library.info", json!({}));
    h.step();
    h.step();
    let (after, still, _) = h.app.ui.toast.clone().expect("a toast");
    assert!(after.contains(why) && !after.contains(unsaved), "{after}");
    assert_eq!(still, until, "{after}");
    let _ = std::fs::remove_dir_all(&dir);
    h.settle(SETTLE);
}

/// Edit in PhotoCraft: a PSD copy (what PhotoCraft saves back to), handed to "PhotoCraft" for
/// the host to find; when the host can't find it, no copy is made.
#[test]
fn edit_in_photocraft_opens_a_psd_copy() {
    let dir = std::env::temp_dir().join(format!("lc-ui-pcraft-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let opened: std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>> = Default::default();
    let installed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (o, i) = (opened.clone(), installed.clone());
    let services = Services {
        png: None,
        open_with: Some(Box::new(move |path: &str, app: &str| {
            o.lock().unwrap().push((path.to_string(), app.to_string()));
            Ok(())
        })),
        check_editor: Some(Box::new(move |app: &str| {
            if app == crate::state::PHOTOCRAFT && !i.load(std::sync::atomic::Ordering::SeqCst) {
                Err("PhotoCraft isn't installed".into())
            } else {
                Ok(crate::EditorCheck::Found(None))
            }
        })),
        ..Default::default()
    };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo().with_fs(), services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let n = h.app.session.catalog.len();
    let params = json!({"command": "photo.editInPhotoCraft", "params": {"dir": dir.to_string_lossy()}});
    let r = h.request("engine.execute", params.clone(), T);
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!((h.app.session.catalog.len(), opened.lock().unwrap().len()), (n, 0), "no copy without PhotoCraft");
    // and it says so, however it was asked for (menu, shortcut, context menu)
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert!(!toast.is_empty(), "the missing editor is reported");
    h.app.ui.toast = None;
    let r = h.app.run("photo.editInPhotoCraft", json!({}));
    assert!(r.is_err() && h.app.ui.toast.is_some(), "{r:?} {:?}", h.app.ui.toast);
    installed.store(true, std::sync::atomic::Ordering::SeqCst);
    let r = h.request("engine.execute", params, T);
    assert_eq!(r["ok"], true, "{r}");
    let calls = opened.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].0.ends_with("-Edit.psd") && std::path::Path::new(&calls[0].0).exists(), "{calls:?}");
    assert_eq!(calls[0].1, "PhotoCraft");
    let d = lightcraft_codecs::decode(&std::fs::read(&calls[0].0).unwrap(), Default::default()).unwrap();
    assert_eq!(d.bit_depth, 16, "16-bit by default");
    // a portable copy: its path is what the host is given; the file follows the settings
    h.app.ui.settings.photocraft_path = "/opt/pc/photocraft".into();
    h.app.ui.settings.photocraft_file.format = crate::state::EditFormat::Tiff;
    h.app.ui.settings.photocraft_file.bit_depth = 8;
    let r = h.request("engine.execute", json!({"command": "photo.editInPhotoCraft", "params": {"dir": dir.to_string_lossy()}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let last = opened.lock().unwrap().last().cloned().unwrap();
    assert!(last.0.ends_with(".tif") && last.1 == "/opt/pc/photocraft", "{last:?}");
    assert!(crate::menus::ui_enabled(&h.app, "photo.editInPhotoCraft"));
    let _ = std::fs::remove_dir_all(&dir);
    h.settle(SETTLE);
}

/// An editor the check found, recording what it opens.
struct RecordingEditor(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

impl crate::services::FoundEditor for RecordingEditor {
    fn open(&mut self, path: &str) -> Result<(), String> {
        self.0.lock().unwrap().push(path.to_string());
        Ok(())
    }

    fn open_all(&mut self, paths: &[String]) -> Result<(), String> {
        self.0.lock().unwrap().extend_from_slice(paths);
        Ok(())
    }
}

/// An editor whose start fails a moment after it began (#4609: in the Flatpak, an editor outside
/// the sandbox whose wrapper can't run): what it waits on is released by the test, and it refuses
/// the files in `refused`.
struct LateFailingEditor {
    opened: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    release: Option<std::sync::mpsc::Receiver<()>>,
    refused: &'static str,
    starts: Vec<Vec<String>>,
    /// Whether its starts fail.
    fails: bool,
}

impl crate::services::FoundEditor for LateFailingEditor {
    fn open(&mut self, path: &str) -> Result<(), String> {
        self.open_all(&[path.to_string()])
    }

    fn open_all(&mut self, paths: &[String]) -> Result<(), String> {
        assert!(paths.iter().all(|p| !p.contains(self.refused)), "a refused file is never handed over: {paths:?}");
        self.opened.lock().unwrap().extend_from_slice(paths);
        self.starts.push(paths.to_vec());
        Ok(())
    }

    fn refuses(&self, path: &str) -> Option<String> {
        path.contains(self.refused).then(|| format!("{path} is inside the sandbox"))
    }

    fn confirm(&mut self) -> Option<crate::services::ConfirmStarts> {
        let starts = std::mem::take(&mut self.starts);
        let release = self.release.take();
        let fails = self.fails;
        Some(Box::new(move || {
            if let Some(release) = release {
                let _ = release.recv();
            }
            starts.into_iter().filter(|_| fails).map(|paths| (paths, "the editor stopped as soon as it was started".to_string())).collect()
        }))
    }
}

/// #4609: an editor whose start fails a moment later is reported, not counted as opened, by Edit
/// In and Open Original alike; the window keeps running frames while that is watched, and a control
/// caller is answered once it is known. A file the editor refuses is skipped, and the others open.
#[test]
fn an_editor_that_fails_after_its_start_is_not_counted_as_opened() {
    use lightcraft_catalog::{Op, Photo, Source};
    let dir = std::env::temp_dir().join(format!("lc-ui-late-fail-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let opened: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = std::sync::Mutex::new(Some(release_rx));
    let o = opened.clone();
    let lookups = std::sync::atomic::AtomicUsize::new(0);
    let services = Services {
        png: None,
        check_editor: Some(Box::new(move |_: &str| {
            let release = release_rx.lock().unwrap().take();
            // the first three starts fail, the fourth works
            let fails = lookups.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 3;
            Ok(crate::EditorCheck::Found(Some(Box::new(LateFailingEditor {
                opened: o.clone(),
                release,
                refused: "SANDBOX",
                starts: Vec::new(),
                fails,
            }))))
        })),
        ..Default::default()
    };
    let mut session = lightcraft_engine::Session::with_demo().with_fs();
    let demo = session.catalog.photos().next().expect("a demo photo").id.0;
    let mut file = |name: &str| {
        let path = dir.join(name);
        std::fs::write(&path, b"raw sensor data").unwrap();
        let id = session.catalog.alloc_photo_id();
        let p = Photo::new(id, Source::File { path: path.to_string_lossy().into_owned() }, name, "NEF", 60, 40, "2026-01-01T10:00:00");
        session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id.0
    };
    let (kept, refused) = (file("DSC_0001.NEF"), file("SANDBOX_0002.NEF"));
    let app = LightcraftApp::new(session, services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.ui.settings.external_editor = "/opt/studio/retoucher".into();

    // the window's own Edit In: answered at once, while the start is still being watched
    let r = h.app.run("photo.editInExternal", json!({"ids": [demo], "dir": dir.to_string_lossy()})).unwrap();
    assert_eq!(r["pending"], true, "{r}");
    assert_eq!(opened.lock().unwrap().len(), 1, "the copy was handed over");
    for _ in 0..3 {
        h.step();
    }
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert!(!toast.contains("opened for editing"), "not told as opened before it is known: {toast}");
    release_tx.send(()).unwrap();
    let until = std::time::Instant::now() + T;
    while !h.app.ui.toast.as_ref().is_some_and(|t| t.0.contains("stopped as soon as it was started")) && std::time::Instant::now() < until {
        h.step();
        std::thread::sleep(Duration::from_millis(5));
    }
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert!(toast.contains("stopped as soon as it was started") && !toast.contains("opened for editing"), "{toast}");

    // a control caller is answered once it is known: the copy is in `failed`, not opened
    let r = h.request("engine.execute", json!({"command": "photo.editInExternal", "params": {"ids": [demo], "dir": dir.to_string_lossy()}}), T);
    assert_eq!(r["ok"], true, "the copy is in the library: {r}");
    assert!(r["result"]["failed"].as_str().is_some_and(|e| e.contains("stopped as soon as it was started")), "{r}");
    assert!(r["result"].get("pending").is_none(), "the answer is the final one: {r}");

    // Open Original: the refused file is skipped with why, the other handed over; its start failed,
    // so nothing opened and the caller gets the error
    opened.lock().unwrap().clear();
    let r = h.request("engine.execute", json!({"command": "photo.openOriginalInExternal", "params": {"ids": [kept, refused]}}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert!(r["error"].as_str().is_some_and(|e| e.contains("stopped as soon as it was started")), "{r}");
    let handed = opened.lock().unwrap().clone();
    assert!(handed.len() == 1 && handed[0].contains("DSC_0001"), "the refused original is not handed over, the other is: {handed:?}");
    // once the editor starts, the other original opens and the refused one is listed with why
    let r = exec(&mut h, "photo.openOriginalInExternal", json!({"ids": [kept, refused]}));
    assert_eq!(r["opened"].as_array().map(Vec::len), Some(1), "{r}");
    assert!(r["failed"].is_null(), "{r}");
    let skipped = r["skipped"].as_array().cloned().unwrap_or_default();
    assert!(skipped.iter().any(|s| s["id"] == refused && s["reason"].as_str().is_some_and(|w| w.contains("sandbox"))), "{r}");
    // the toast says one original was skipped, and why, not only that the other opened
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert!(toast.contains("DSC_0001.NEF opened in the other editor"), "{toast}");
    assert!(toast.contains("1 original skipped") && toast.contains("inside the sandbox"), "{toast}");
    let _ = std::fs::remove_dir_all(&dir);
    h.settle(SETTLE);
}

/// Edit In and Open Original with several photos look for the editor once (#4609: in the Flatpak
/// each lookup asks the computer outside the sandbox, on the interface thread): what the check
/// found opens every file. `open_with` and `open_all_with` count as lookups, as the desktop's do.
#[test]
fn several_photos_look_for_the_editor_once() {
    use lightcraft_catalog::{Op, Photo, Source};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let dir = std::env::temp_dir().join(format!("lc-ui-once-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let lookups = std::sync::Arc::new(AtomicUsize::new(0));
    let opened: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
    let (l1, l2, l3, o) = (lookups.clone(), lookups.clone(), lookups.clone(), opened.clone());
    let services = Services {
        png: None,
        open_with: Some(Box::new(move |_: &str, _: &str| {
            l1.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })),
        open_all_with: Some(Box::new(move |_: &[String], _: &str| {
            l2.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })),
        check_editor: Some(Box::new(move |_: &str| {
            l3.fetch_add(1, Ordering::SeqCst);
            Ok(crate::EditorCheck::Found(Some(Box::new(RecordingEditor(o.clone())))))
        })),
        ..Default::default()
    };
    let mut session = lightcraft_engine::Session::with_demo().with_fs();
    let demos: Vec<u64> = session.catalog.photos().map(|p| p.id.0).take(3).collect();
    let mut file = |name: &str| {
        let path = dir.join(name);
        std::fs::write(&path, b"raw sensor data").unwrap();
        let id = session.catalog.alloc_photo_id();
        let p = Photo::new(id, Source::File { path: path.to_string_lossy().into_owned() }, name, "NEF", 60, 40, "2026-01-01T10:00:00");
        session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id.0
    };
    let mut original_paths = Vec::new();
    let mut file = |name: &str| {
        let id = file(name);
        original_paths.push(dir.join(name).to_string_lossy().into_owned());
        id
    };
    let originals = [file("DSC_0001.NEF"), file("DSC_0002.NEF")];
    let app = LightcraftApp::new(session, services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.ui.settings.external_editor = "/opt/studio/retoucher".into();

    let r = exec(&mut h, "photo.editInExternal", json!({"ids": demos, "dir": dir.to_string_lossy()}));
    // each file once, none in place of another (sorted: the order is the editor's business)
    let sorted = |mut v: Vec<String>| {
        v.sort();
        v
    };
    let mut copies: Vec<String> = r["copies"].as_array().into_iter().flatten().filter_map(|c| c["path"].as_str().map(str::to_string)).collect();
    assert!(copies.len() > 1, "{r}");
    copies = sorted(copies);
    copies.dedup();
    assert!(copies.len() > 1, "the copies are different files: {r}");
    assert_eq!(sorted(opened.lock().unwrap().clone()), copies, "every copy opens in what the check found, once");
    assert_eq!(lookups.load(Ordering::SeqCst), 1, "one lookup for {} copies", copies.len());

    opened.lock().unwrap().clear();
    let r = exec(&mut h, "photo.openOriginalInExternal", json!({"ids": originals}));
    assert_eq!(r["opened"].as_array().map(Vec::len), Some(2), "{r}");
    assert_eq!(sorted(opened.lock().unwrap().clone()), sorted(original_paths), "both originals, each once");
    assert_eq!(lookups.load(Ordering::SeqCst), 2, "one more lookup for both originals");
    let _ = std::fs::remove_dir_all(&dir);
    h.settle(SETTLE);
}

/// Run frames until `rx` has the answer to a control request; `None` on timeout.
fn answer(h: &mut Headless, rx: &std::sync::mpsc::Receiver<serde_json::Value>) -> Option<serde_json::Value> {
    let until = std::time::Instant::now() + T;
    while std::time::Instant::now() < until {
        h.step();
        if let Ok(v) = rx.try_recv() {
            return Some(v);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    None
}

/// Run frames for a moment and say whether `rx` got another answer meanwhile.
fn answered_again(h: &mut Headless, rx: &std::sync::mpsc::Receiver<serde_json::Value>) -> bool {
    for _ in 0..20 {
        h.step();
        std::thread::sleep(Duration::from_millis(5));
        if rx.try_recv().is_ok() {
            return true;
        }
    }
    false
}

/// How many editor lookups (#4609) are running: each shows as an `editorLookup` activity row
/// from the moment it starts until its result is taken.
fn lookups_running(h: &Headless) -> usize {
    h.app.session.activity.list().iter().filter(|row| row.kind == "editorLookup").count()
}

/// Edit In and Open Original whose editor lookup is slow (#4609: in the Flatpak it asks the
/// computer outside the sandbox, on a disk that may hang): the lookup runs off the interface
/// thread, which keeps answering meanwhile, and the action goes on with the editor it found, on the
/// photos selected when it was asked for. A control caller gets one answer, the final one; a lookup
/// that fails makes no copy, and one that ends after another library was opened opens nothing.
#[test]
fn a_slow_editor_lookup_keeps_the_window_answering() {
    use lightcraft_catalog::{Op, Photo, Source};
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = std::env::temp_dir().join(format!("lc-ui-slow-lookup-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let opened: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = std::sync::Arc::new(std::sync::Mutex::new(release_rx));
    let missing = std::sync::Arc::new(AtomicBool::new(false));
    let (o, m) = (opened.clone(), missing.clone());
    let services = Services {
        png: None,
        check_editor: Some(Box::new(move |_: &str| {
            let (o, m, release) = (o.clone(), m.clone(), release_rx.clone());
            Ok(crate::EditorCheck::Lookup(Box::new(move || {
                // the host answers only when the test lets it
                let _ = release.lock().unwrap().recv();
                if m.load(Ordering::SeqCst) {
                    return Err("the editor isn't installed".into());
                }
                Ok(Some(Box::new(RecordingEditor(o)) as Box<dyn crate::FoundEditor>))
            })))
        })),
        ..Default::default()
    };
    let mut session = lightcraft_engine::Session::with_demo().with_fs();
    let demos: Vec<(u64, String)> = session.catalog.photos().take(2).map(|p| (p.id.0, p.file_name.clone())).collect();
    let path = dir.join("DSC_0001.NEF");
    std::fs::write(&path, b"raw sensor data").unwrap();
    let original = session.catalog.alloc_photo_id();
    let p = Photo::new(original, Source::File { path: path.to_string_lossy().into_owned() }, "DSC_0001.NEF", "NEF", 60, 40, "2026-01-01T10:00:00");
    session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let app = LightcraftApp::new(session, services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.ui.settings.external_editor = "/opt/studio/retoucher".into();
    let stem = |name: &str| std::path::Path::new(name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    assert_ne!(stem(&demos[0].1), stem(&demos[1].1), "two photos told apart by name");

    // Edit In of the selection, asked by a control caller: held while the editor is looked for
    exec(&mut h, "library.select", json!({"ids": [demos[0].0]}));
    let n = h.app.session.catalog.len();
    let rx = h.send("engine.execute", json!({"command": "photo.editInExternal", "params": {"dir": dir.to_string_lossy()}})).unwrap();
    let frames = h.frames();
    // the window goes on drawing and answering: another request is answered, and changes the selection
    exec(&mut h, "library.select", json!({"ids": [demos[1].0]}));
    assert!(h.step_until(T, |h| lookups_running(h) == 1), "the editor is being looked for");
    assert!(h.frames() > frames, "frames ran while the editor was looked for");
    assert_eq!(h.app.session.selected(), vec![lightcraft_catalog::PhotoId(demos[1].0)], "the request was answered meanwhile");
    assert!(rx.try_recv().is_err(), "not answered before the editor is found");
    assert!(opened.lock().unwrap().is_empty() && h.app.session.catalog.len() == n, "no copy before the editor is found");
    release_tx.send(()).unwrap();
    let r = answer(&mut h, &rx).expect("answered once the editor is found");
    assert_eq!(r["ok"], true, "{r}");
    assert!(r["result"].get("pending").is_none() && r["result"]["failed"].is_null(), "the final answer: {r}");
    let handed = opened.lock().unwrap().clone();
    assert_eq!(handed.len(), 1, "{handed:?}");
    assert!(handed[0].contains(&stem(&demos[0].1)), "a copy of the photo selected when it was asked for: {handed:?}");
    assert!(!answered_again(&mut h, &rx), "one answer");
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert!(toast.contains("opened for editing"), "{toast}");

    // Open Original from the window: answered at once as pending, told once the editor is found
    opened.lock().unwrap().clear();
    h.app.ui.toast = None;
    let r = h.app.run("photo.openOriginalInExternal", json!({"ids": [original.0]})).unwrap();
    assert_eq!(r["pending"], true, "{r}");
    assert!(h.step_until(T, |h| lookups_running(h) == 1), "the editor is being looked for");
    assert!(opened.lock().unwrap().is_empty() && h.app.ui.toast.is_none(), "nothing told before the editor is found");
    release_tx.send(()).unwrap();
    assert!(h.step_until(T, |h| h.app.ui.toast.as_ref().is_some_and(|t| t.0.contains("opened in the other editor"))));
    assert_eq!(*opened.lock().unwrap(), vec![path.to_string_lossy().into_owned()]);

    // a lookup that finds no editor: no copy, and the caller is told why
    opened.lock().unwrap().clear();
    missing.store(true, Ordering::SeqCst);
    let n = h.app.session.catalog.len();
    let rx =
        h.send("engine.execute", json!({"command": "photo.editInExternal", "params": {"ids": [demos[0].0], "dir": dir.to_string_lossy()}})).unwrap();
    release_tx.send(()).unwrap();
    let r = answer(&mut h, &rx).expect("answered");
    assert_eq!(r["ok"], false, "{r}");
    assert!(r["error"].as_str().is_some_and(|e| e.contains("isn't installed")), "{r}");
    assert_eq!(h.app.session.catalog.len(), n, "no copy without the editor");
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert!(toast.contains("isn't installed"), "{toast}");
    missing.store(false, Ordering::SeqCst);

    // another library opened while the editor is looked for: nothing of the old one is made or opened
    let rx =
        h.send("engine.execute", json!({"command": "photo.editInExternal", "params": {"ids": [demos[0].0], "dir": dir.to_string_lossy()}})).unwrap();
    let rx2 = h.send("engine.execute", json!({"command": "photo.openOriginalInExternal", "params": {"ids": [original.0]}})).unwrap();
    assert!(h.step_until(T, |h| lookups_running(h) == 2), "both look for the editor");
    let stores = lightcraft_engine::library::LibraryStores {
        dir: "other".into(),
        catalog: Box::new(lightcraft_catalog::MemStore::new()),
        files: Box::new(lightcraft_catalog::MemStore::new()),
        on_disk: false,
    };
    h.app.session.open_library_in(stores, true).unwrap();
    let n = h.app.session.catalog.len();
    h.app.ui.toast = None;
    release_tx.send(()).unwrap();
    release_tx.send(()).unwrap();
    for rx in [&rx, &rx2] {
        let r = answer(&mut h, rx).expect("answered");
        assert_eq!(r["ok"], false, "{r}");
        assert!(r["error"].as_str().is_some_and(|e| e.contains("another library")), "{r}");
    }
    assert!(opened.lock().unwrap().is_empty() && h.app.session.catalog.len() == n, "nothing made or opened");
    assert!(h.app.ui.toast.is_none(), "nothing told in the other library: {:?}", h.app.ui.toast);
    let _ = std::fs::remove_dir_all(&dir);
    h.settle(SETTLE);
}

/// Edit In (and Open Original) whose editor is looked for slowly (#4609) acts on the photos selected when it was asked
/// for, as far as they are still there once the editor is found: with none it is refused at once,
/// in the engine's words, before anything is looked for; a photo that left the library meanwhile
/// is left out and the others go on; with none left it is refused as with none. The lookup shows
/// as an activity while it runs.
#[test]
fn an_editor_lookup_edits_only_the_photos_still_there() {
    use lightcraft_catalog::PhotoId;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let dir = std::env::temp_dir().join(format!("lc-ui-lookup-there-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let opened: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = std::sync::Arc::new(std::sync::Mutex::new(release_rx));
    let lookups = std::sync::Arc::new(AtomicUsize::new(0));
    let (o, l) = (opened.clone(), lookups.clone());
    let services = Services {
        png: None,
        check_editor: Some(Box::new(move |_: &str| {
            let (o, l, release) = (o.clone(), l.clone(), release_rx.clone());
            Ok(crate::EditorCheck::Lookup(Box::new(move || {
                l.fetch_add(1, Ordering::SeqCst);
                let _ = release.lock().unwrap().recv();
                Ok(Some(Box::new(RecordingEditor(o)) as Box<dyn crate::FoundEditor>))
            })))
        })),
        ..Default::default()
    };
    let session = lightcraft_engine::Session::with_demo().with_fs();
    let demos: Vec<(u64, String)> = session.catalog.photos().take(5).map(|p| (p.id.0, p.file_name.clone())).collect();
    let app = LightcraftApp::new(session, services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.ui.settings.external_editor = "/opt/studio/retoucher".into();
    let stem = |name: &str| std::path::Path::new(name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let params = json!({"command": "photo.editInExternal", "params": {"dir": dir.to_string_lossy()}});
    let looking = |h: &Headless| h.app.session.activity.list().iter().any(|row| row.kind == "editorLookup");

    // nothing selected, no active photo: refused at once, as the engine refuses an Edit In of none
    h.app.session.selection = Default::default();
    let none = h.app.session.execute("photo.editExternal", &json!({"dir": dir.to_string_lossy()})).unwrap_err().to_string();
    let n = h.app.session.catalog.len();
    let rx = h.send("engine.execute", params.clone()).unwrap();
    let r = answer(&mut h, &rx).expect("answered");
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(r["error"].as_str(), Some(none.as_str()), "{r}");
    // what is selected afterwards is never edited: nothing was looked for
    exec(&mut h, "library.select", json!({"ids": [demos[0].0]}));
    for _ in 0..5 {
        h.step();
    }
    assert_eq!(lookups.load(Ordering::SeqCst), 0, "nothing looked for");
    assert!(!looking(&h));
    assert!(opened.lock().unwrap().is_empty() && h.app.session.catalog.len() == n, "no copy");

    // two photos; the active one leaves the library (Delete Permanently, which selects another) while
    // the editor is looked for: the other is copied
    exec(&mut h, "library.select", json!({"ids": [demos[0].0, demos[1].0]}));
    let active = h.app.session.active().expect("an active photo").0;
    let (gone, kept) = if active == demos[0].0 { (&demos[0], &demos[1]) } else { (&demos[1], &demos[0]) };
    let rx = h.send("engine.execute", params.clone()).unwrap();
    assert!(h.step_until(T, |h| looking(h)), "the lookup shows as an activity");
    exec(&mut h, "photo.deletePermanently", json!({"ids": [gone.0]}));
    assert!(h.app.session.catalog.photo(PhotoId(gone.0)).is_none());
    release_tx.send(()).unwrap();
    let r = answer(&mut h, &rx).expect("answered");
    assert_eq!(r["ok"], true, "{r}");
    assert!(r["result"]["notMade"].is_null(), "the photo gone is left out, not failed: {r}");
    let handed = opened.lock().unwrap().clone();
    assert_eq!(handed.len(), 1, "{handed:?}");
    assert!(handed[0].contains(&stem(&kept.1)), "{handed:?}");
    assert!(h.step_until(T, |h| !looking(h)), "the activity ends with the lookup");

    edit_in_named_while_photos_leave(&mut h, &params, (&demos[3], &demos[4]), &opened, &release_tx, &none);

    // the only photo leaves the library meanwhile: refused as with none, no copy
    opened.lock().unwrap().clear();
    exec(&mut h, "library.select", json!({"ids": [demos[2].0]}));
    let rx = h.send("engine.execute", params.clone()).unwrap();
    assert!(h.step_until(T, |h| lookups_running(h) == 1), "the editor is being looked for");
    exec(&mut h, "photo.deletePermanently", json!({"ids": [demos[2].0]}));
    assert!(h.app.session.active().is_some(), "the removal selected another photo, which is not what was asked for");
    let n = h.app.session.catalog.len();
    release_tx.send(()).unwrap();
    let r = answer(&mut h, &rx).expect("answered");
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(r["error"].as_str(), Some(none.as_str()), "{r}");
    assert!(opened.lock().unwrap().is_empty() && h.app.session.catalog.len() == n, "no copy");

    open_original_while_imports_are_undone(&mut h, &dir, &opened, &release_tx);
    let _ = std::fs::remove_dir_all(&dir);
    h.settle(SETTLE);
}

/// [`an_editor_lookup_edits_only_the_photos_still_there`] with the photos named by `ids` (a control or MCP call):
/// `gone` leaves the library while the editor is looked for, `kept` is still copied and `gone` is named in `notMade`;
/// with none of them left it is refused as with none (`none`).
fn edit_in_named_while_photos_leave(
    h: &mut Headless,
    params: &serde_json::Value,
    (gone, kept): (&(u64, String), &(u64, String)),
    opened: &std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    release_tx: &std::sync::mpsc::Sender<()>,
    none: &str,
) {
    let stem = |name: &str| std::path::Path::new(name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    // named by `ids` (a control or MCP call), the first leaving the library meanwhile: the other is still copied,
    // and the one gone is named in `notMade`, with why
    opened.lock().unwrap().clear();
    let mut named = params.clone();
    named["params"]["ids"] = json!([gone.0, kept.0]);
    let rx = h.send("engine.execute", named.clone()).unwrap();
    assert!(h.step_until(T, |h| lookups_running(h) == 1), "the editor is being looked for");
    exec(h, "photo.deletePermanently", json!({"ids": [gone.0]}));
    release_tx.send(()).unwrap();
    let r = answer(h, &rx).expect("answered");
    assert_eq!(r["ok"], true, "{r}");
    let not_made = r["result"]["notMade"].as_array().cloned().unwrap_or_default();
    assert_eq!(not_made.len(), 1, "{r}");
    assert_eq!(not_made[0]["id"].as_u64(), Some(gone.0), "{r}");
    assert!(not_made[0]["error"].as_str().is_some_and(|e| !e.is_empty()), "{r}");
    let handed = opened.lock().unwrap().clone();
    assert_eq!(handed.len(), 1, "{handed:?}");
    assert!(handed[0].contains(&stem(&kept.1)), "{handed:?}");
    // named, none of them left: refused as with none, no copy
    opened.lock().unwrap().clear();
    named["params"]["ids"] = json!([kept.0]);
    let rx = h.send("engine.execute", named).unwrap();
    assert!(h.step_until(T, |h| lookups_running(h) == 1), "the editor is being looked for");
    exec(h, "photo.deletePermanently", json!({"ids": [kept.0]}));
    let n = h.app.session.catalog.len();
    release_tx.send(()).unwrap();
    let r = answer(h, &rx).expect("answered");
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(r["error"].as_str(), Some(none), "{r}");
    assert!(opened.lock().unwrap().is_empty() && h.app.session.catalog.len() == n, "no copy");
}

/// [`an_editor_lookup_edits_only_the_photos_still_there`] for Open Original, the photos leaving by
/// an undo of their import while the editor lookup (released by `release_tx`) is held.
fn open_original_while_imports_are_undone(
    h: &mut Headless,
    dir: &std::path::Path,
    opened: &std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    release_tx: &std::sync::mpsc::Sender<()>,
) {
    use lightcraft_catalog::PhotoId;
    // Open Original the same way, the photos leaving by an undo of their import: the original of a
    // photo gone meanwhile isn't opened, the other is; with none left it is refused as with none.
    // Named by `ids`, the one gone is skipped as "no such photo", as when nothing is looked for
    let mut import = |name: &str, seed: u8| {
        let path = dir.join(name);
        write_test_png(&path, seed);
        let r = exec(h, "library.import", json!({"paths": [path.to_string_lossy()]}));
        (PhotoId(r["imported"][0].as_u64().expect("imported")), path.to_string_lossy().into_owned())
    };
    let (a, b) = (import("a.png", 1), import("b.png", 2));
    let none = h.app.run("photo.openOriginalInExternal", json!({"ids": []})).unwrap_err();
    for named in [false, true] {
        opened.lock().unwrap().clear();
        exec(h, "library.select", json!({"ids": [a.0.0, b.0.0]}));
        let given = if named { json!({"ids": [a.0.0, b.0.0]}) } else { json!({}) };
        let rx = h.send("engine.execute", json!({"command": "photo.openOriginalInExternal", "params": given})).unwrap();
        assert!(h.step_until(T, |h| lookups_running(h) == 1), "the editor is being looked for");
        // (b was imported last)
        exec(h, "edit.undo", json!({}));
        assert!(h.app.session.catalog.photo(b.0).is_none(), "the undo took b out");
        release_tx.send(()).unwrap();
        let r = answer(h, &rx).expect("answered");
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(*opened.lock().unwrap(), vec![a.1.clone()], "only the original still in the library");
        let skipped = r["result"]["skipped"].as_array().cloned().unwrap_or_default();
        if named {
            assert!(skipped.len() == 1 && skipped[0]["id"] == b.0.0 && skipped[0]["reason"] == "no such photo", "{r}");
        } else {
            assert!(skipped.is_empty(), "a selected photo that left is left out, as the selection leaves it: {r}");
        }
        exec(h, "edit.redo", json!({}));
        assert!(h.app.session.catalog.photo(b.0).is_some(), "the redo brought b back");
    }
    let rx = h.send("engine.execute", json!({"command": "photo.openOriginalInExternal", "params": {"ids": [b.0.0]}})).unwrap();
    assert!(h.step_until(T, |h| lookups_running(h) == 1), "the editor is being looked for");
    exec(h, "edit.undo", json!({}));
    let gone = h.app.run("photo.openOriginalInExternal", json!({"ids": [b.0.0]})).unwrap_err();
    assert!(gone.contains("no such photo"), "{gone}");
    opened.lock().unwrap().clear();
    release_tx.send(()).unwrap();
    let r = answer(h, &rx).expect("answered");
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(r["error"].as_str(), Some(gone.as_str()), "refused as a photo named that isn't there: {r}");
    exec(h, "library.select", json!({"ids": [a.0.0]}));
    let rx = h.send("engine.execute", json!({"command": "photo.openOriginalInExternal", "params": {}})).unwrap();
    assert!(h.step_until(T, |h| lookups_running(h) == 1), "the editor is being looked for");
    exec(h, "edit.undo", json!({}));
    assert!(h.app.session.catalog.photo(a.0).is_none(), "the undo took a out");
    release_tx.send(()).unwrap();
    let r = answer(h, &rx).expect("answered");
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(r["error"].as_str(), Some(none.as_str()), "{r}");
    assert!(opened.lock().unwrap().is_empty(), "nothing more opened");
}

/// Write a small PNG at `path`, told apart from others by `seed`.
fn write_test_png(path: &std::path::Path, seed: u8) {
    let img = lightcraft_raster::Rgba8::from_fn(24, 16, |x, y| [(x * 9) as u8, (y * 13) as u8, seed, 255]);
    let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// What the user does while Edit In or Open Original waits for its editor (#4609).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Meanwhile {
    Nothing,
    /// Selects nothing (no active photo either).
    Cleared,
    /// Selects another photo.
    Changed,
    /// Keeps the same photos selected, with another one active.
    ActiveMoved,
    /// Deletes the active photo permanently (which selects another).
    ActiveRemoved,
}

/// An Edit In or Open Original asked for before its editor lookup ends (#4609) works on what was
/// asked for, and leaves what the user did meanwhile alone: whether the selection was cleared,
/// changed, or its active photo removed, with `ids` given or not, the photos asked for (as far as
/// they are still there) are copied or opened, and the selection the user has then stays; the
/// copies become the selection only when it is still the one they were asked from.
#[test]
fn an_editor_lookup_leaves_what_the_user_did_meanwhile() {
    for edit in [true, false] {
        for named in [false, true] {
            for meanwhile in [Meanwhile::Nothing, Meanwhile::Cleared, Meanwhile::Changed, Meanwhile::ActiveMoved, Meanwhile::ActiveRemoved] {
                meanwhile_case(edit, named, meanwhile);
            }
        }
    }
}

/// One case of [`an_editor_lookup_leaves_what_the_user_did_meanwhile`]: x and y selected (x active)
/// of x, y and z; Edit In (`edit`) or Open Original asked for, with their `ids` or not (`named`);
/// the user does `meanwhile` while the editor is looked for.
fn meanwhile_case(edit: bool, named: bool, meanwhile: Meanwhile) {
    let case = format!("{} named={named} {meanwhile:?}", if edit { "Edit In" } else { "Open Original" });
    let dir = std::env::temp_dir().join(format!("lc-ui-meanwhile-{}-{edit}-{named}-{meanwhile:?}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let opened: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = std::sync::Arc::new(std::sync::Mutex::new(release_rx));
    let o = opened.clone();
    let services = Services {
        png: None,
        check_editor: Some(Box::new(move |_: &str| {
            let (o, release) = (o.clone(), release_rx.clone());
            Ok(crate::EditorCheck::Lookup(Box::new(move || {
                let _ = release.lock().unwrap().recv();
                Ok(Some(Box::new(RecordingEditor(o)) as Box<dyn crate::FoundEditor>))
            })))
        })),
        ..Default::default()
    };
    let mut session = lightcraft_engine::Session::new().with_fs();
    let paths: Vec<String> = ["x.png", "y.png", "z.png"]
        .iter()
        .zip(1u8..)
        .map(|(name, seed)| {
            let path = dir.join(name);
            write_test_png(&path, seed);
            path.to_string_lossy().into_owned()
        })
        .collect();
    let r = session.execute("library.import", &json!({"paths": paths})).unwrap();
    let ids: Vec<u64> = r["imported"].as_array().unwrap().iter().filter_map(serde_json::Value::as_u64).collect();
    assert_eq!(ids.len(), 3, "{case}: {r}");
    let mut h = Headless::new(LightcraftApp::new(session, services), [1200.0, 800.0], 1.0);
    h.app.ui.settings.external_editor = "/opt/studio/retoucher".into();
    exec(&mut h, "library.select", json!({"ids": [ids[0], ids[1]], "active": ids[0]}));
    let n = h.app.session.catalog.len();
    let command = if edit { "photo.editInExternal" } else { "photo.openOriginalInExternal" };
    let params = if named { json!({"ids": [ids[0], ids[1]]}) } else { json!({}) };
    let rx = h.send("engine.execute", json!({"command": command, "params": params})).unwrap();
    assert!(h.step_until(T, |h| h.app.session.activity.list().iter().any(|row| row.kind == "editorLookup")), "{case}: looked for");
    do_meanwhile(&mut h, &ids, meanwhile);
    let users = h.app.session.selection.clone();
    release_tx.send(()).unwrap();
    let r = answer(&mut h, &rx).expect("answered");
    let handed = opened.lock().unwrap().clone();
    // the photos asked for that are still there
    let there: Vec<usize> = if meanwhile == Meanwhile::ActiveRemoved { vec![1] } else { vec![0, 1] };
    if edit {
        let stems: Vec<String> = there.iter().map(|i| ["x", "y", "z"][*i].to_string()).collect();
        let originals: Vec<u64> = there.iter().map(|i| ids[*i]).collect();
        // a photo the caller named that left meanwhile got no copy, and the result says so; one of the selection is
        // left out as the selection leaves it out
        let not_made: Vec<u64> = if named && meanwhile == Meanwhile::ActiveRemoved { vec![ids[0]] } else { Vec::new() };
        check_edit_in_meanwhile(&case, &h, &r, &handed, &originals, &stems, &not_made, meanwhile == Meanwhile::Nothing, &users);
        assert_eq!(h.app.session.catalog.len(), n - usize::from(meanwhile == Meanwhile::ActiveRemoved) + originals.len(), "{case}");
    } else {
        assert_eq!(r["ok"], true, "{case}: {r}");
        let mut want: Vec<String> = there.iter().map(|i| paths[*i].clone()).collect();
        let mut got = handed.clone();
        want.sort();
        got.sort();
        assert_eq!(got, want, "{case}: the originals asked for, still there");
        let skipped = r["result"]["skipped"].as_array().cloned().unwrap_or_default();
        if named && meanwhile == Meanwhile::ActiveRemoved {
            assert!(skipped.len() == 1 && skipped[0]["id"] == ids[0] && skipped[0]["reason"] == "no such photo", "{case}: {r}");
        } else {
            assert!(skipped.is_empty(), "{case}: {r}");
        }
        assert_eq!(h.app.session.selection, users, "{case}: Open Original leaves the selection");
    }
    let _ = std::fs::remove_dir_all(&dir);
    h.settle(SETTLE);
}

/// An Edit In of x that waited for its editor while the user went to y (#4609) doesn't move them off y once the copy is
/// made: y stays the active photo without becoming the previous one or getting an automatic version, and Paste Settings
/// from Previous still pastes x's settings, from the photo they left.
#[test]
fn an_editor_lookup_leaves_the_previous_photo_alone() {
    use lightcraft_catalog::PhotoId;
    let dir = std::env::temp_dir().join(format!("lc-ui-lookup-previous-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let opened: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = std::sync::Arc::new(std::sync::Mutex::new(release_rx));
    let o = opened.clone();
    let services = Services {
        png: None,
        check_editor: Some(Box::new(move |_: &str| {
            let (o, release) = (o.clone(), release_rx.clone());
            Ok(crate::EditorCheck::Lookup(Box::new(move || {
                let _ = release.lock().unwrap().recv();
                Ok(Some(Box::new(RecordingEditor(o)) as Box<dyn crate::FoundEditor>))
            })))
        })),
        ..Default::default()
    };
    let mut session = lightcraft_engine::Session::new().with_fs();
    let paths: Vec<String> = ["x.png", "y.png", "z.png"]
        .iter()
        .zip(1u8..)
        .map(|(name, seed)| {
            let path = dir.join(name);
            write_test_png(&path, seed);
            path.to_string_lossy().into_owned()
        })
        .collect();
    let r = session.execute("library.import", &json!({"paths": paths})).unwrap();
    let ids: Vec<u64> = r["imported"].as_array().unwrap().iter().filter_map(serde_json::Value::as_u64).collect();
    let (x, y, z) = (ids[0], ids[1], ids[2]);
    let mut h = Headless::new(LightcraftApp::new(session, services), [1200.0, 800.0], 1.0);
    h.app.ui.settings.external_editor = "/opt/studio/retoucher".into();
    exec(&mut h, "library.select", json!({"ids": [y]}));
    exec(&mut h, "develop.set", json!({"control": "light.exposure", "value": 1.0}));
    exec(&mut h, "library.select", json!({"ids": [x]}));
    exec(&mut h, "develop.set", json!({"control": "light.exposure", "value": -1.0}));
    let rx = h.send("engine.execute", json!({"command": "photo.editInExternal", "params": {}})).unwrap();
    assert!(h.step_until(T, |h| h.app.session.activity.list().iter().any(|row| row.kind == "editorLookup")), "looked for");
    exec(&mut h, "library.select", json!({"ids": [y]}));
    // (an edit since y's last version: leaving y now would version it)
    exec(&mut h, "develop.set", json!({"control": "light.exposure", "value": 0.5}));
    let versions = |h: &Headless| h.app.session.catalog.photo(PhotoId(y)).unwrap().versions.len();
    let (users, previous, kept) = (h.app.session.selection.clone(), h.app.session.previous_active, versions(&h));
    assert_eq!(previous, Some(PhotoId(x)), "the user left x");
    release_tx.send(()).unwrap();
    let r = answer(&mut h, &rx).expect("answered");
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["copies"][0]["original"].as_u64(), Some(x), "x was copied: {r}");
    assert_eq!(h.app.session.selection, users, "y stays selected");
    assert_eq!(h.app.session.previous_active, previous, "the previous photo is still x");
    assert_eq!(versions(&h), kept, "no automatic version of y, which nobody left");
    let pasted = exec(&mut h, "develop.pastePrevious", json!({"ids": [z]}));
    assert_eq!(pasted["from"].as_u64(), Some(x), "{pasted}");
    let _ = std::fs::remove_dir_all(&dir);
    h.settle(SETTLE);
}

/// What happens to x's file in [`open_original_takes_the_files_as_they_are_once_the_editor_is_found`].
#[derive(Clone, Copy, Debug)]
enum FileMeanwhile {
    /// x renamed away, and y renamed to x's old name.
    Swapped,
    /// x's file deleted from the disk.
    Missing,
    /// x moved to another folder.
    Moved,
}

/// Open Original that waits for its editor (#4609) opens each photo's file as the library has it once the editor is
/// found, not the path the photo had when it was asked for: a photo renamed (and another given its old name), moved to
/// another folder, or whose file went missing meanwhile is opened at its new path or skipped with why, and another
/// photo's file is never opened in its place. Whether the photos were named or selected.
#[test]
fn open_original_takes_the_files_as_they_are_once_the_editor_is_found() {
    for named in [false, true] {
        for meanwhile in [FileMeanwhile::Swapped, FileMeanwhile::Missing, FileMeanwhile::Moved] {
            open_original_file_case(named, meanwhile);
        }
    }
}

/// One case of [`open_original_takes_the_files_as_they_are_once_the_editor_is_found`].
fn open_original_file_case(named: bool, meanwhile: FileMeanwhile) {
    use lightcraft_catalog::{PhotoId, Source};
    let case = format!("{meanwhile:?} named={named}");
    let dir = std::env::temp_dir().join(format!("lc-ui-lookup-files-{}-{meanwhile:?}-{named}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("other")).unwrap();
    let opened: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = std::sync::Arc::new(std::sync::Mutex::new(release_rx));
    let o = opened.clone();
    let services = Services {
        png: None,
        check_editor: Some(Box::new(move |_: &str| {
            let (o, release) = (o.clone(), release_rx.clone());
            Ok(crate::EditorCheck::Lookup(Box::new(move || {
                let _ = release.lock().unwrap().recv();
                Ok(Some(Box::new(RecordingEditor(o)) as Box<dyn crate::FoundEditor>))
            })))
        })),
        ..Default::default()
    };
    let mut session = lightcraft_engine::Session::new().with_fs();
    let paths: Vec<String> = ["x.png", "y.png"]
        .iter()
        .zip(1u8..)
        .map(|(name, seed)| {
            let path = dir.join(name);
            write_test_png(&path, seed);
            path.to_string_lossy().into_owned()
        })
        .collect();
    let r = session.execute("library.import", &json!({"paths": paths})).unwrap();
    let ids: Vec<u64> = r["imported"].as_array().unwrap().iter().filter_map(serde_json::Value::as_u64).collect();
    let (x, y) = (ids[0], ids[1]);
    let mut h = Headless::new(LightcraftApp::new(session, services), [1200.0, 800.0], 1.0);
    h.app.ui.settings.external_editor = "/opt/studio/retoucher".into();
    let file_of = |h: &Headless, id: u64| match &h.app.session.catalog.photo(PhotoId(id)).unwrap().source {
        Source::File { path } => std::path::absolute(path).unwrap().to_string_lossy().into_owned(),
        other => panic!("{other:?}"),
    };
    // asked for x and y: y stays as it is, and is opened either way
    exec(&mut h, "library.select", json!({"ids": [x, y]}));
    let given = if named { json!({"ids": [x, y]}) } else { json!({}) };
    let rx = h.send("engine.execute", json!({"command": "photo.openOriginalInExternal", "params": given})).unwrap();
    assert!(h.step_until(T, |h| h.app.session.activity.list().iter().any(|row| row.kind == "editorLookup")), "{case}: looked for");
    let asked_x = file_of(&h, x);
    match meanwhile {
        FileMeanwhile::Swapped => {
            exec(&mut h, "photo.rename", json!({"ids": [x], "template": "q"}));
            exec(&mut h, "photo.rename", json!({"ids": [y], "template": "x"}));
            assert_eq!(file_of(&h, y), asked_x, "{case}: y now has x's old name");
        }
        FileMeanwhile::Missing => std::fs::remove_file(&asked_x).unwrap(),
        FileMeanwhile::Moved => {
            exec(&mut h, "photo.moveToFolder", json!({"folder": dir.join("other").to_string_lossy(), "ids": [x]}));
            assert!(!std::path::Path::new(&asked_x).exists(), "{case}: x moved");
        }
    }
    let (now_x, now_y) = (file_of(&h, x), file_of(&h, y));
    release_tx.send(()).unwrap();
    let r = answer(&mut h, &rx).expect("answered");
    assert_eq!(r["ok"], true, "{case}: {r}");
    let mut handed = opened.lock().unwrap().clone();
    let reported: Vec<(u64, String)> =
        r["result"]["opened"].as_array().unwrap().iter().map(|o| (o["id"].as_u64().unwrap(), o["path"].as_str().unwrap().to_string())).collect();
    let skipped = r["result"]["skipped"].as_array().cloned().unwrap_or_default();
    handed.sort();
    match meanwhile {
        FileMeanwhile::Missing => {
            assert_eq!(handed, vec![now_y.clone()], "{case}: only y's file, x's is gone");
            assert_eq!(reported, vec![(y, now_y)], "{case}: {r}");
            assert!(
                skipped.len() == 1 && skipped[0]["id"] == x && skipped[0]["reason"].as_str().is_some_and(|s| !s.is_empty()),
                "{case}: x skipped with why: {r}"
            );
        }
        FileMeanwhile::Swapped | FileMeanwhile::Moved => {
            assert_ne!(now_x, asked_x, "{case}: x's file is elsewhere now");
            let mut both = vec![now_x.clone(), now_y.clone()];
            both.sort();
            assert_eq!(handed, both, "{case}: each photo's own file as it is now");
            assert!(reported.contains(&(x, now_x)) && reported.contains(&(y, now_y)), "{case}: {r}");
            assert!(skipped.is_empty(), "{case}: {r}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    h.settle(SETTLE);
}

/// What the user does in [`meanwhile_case`], with x, y and z (`ids`).
fn do_meanwhile(h: &mut Headless, ids: &[u64], meanwhile: Meanwhile) {
    match meanwhile {
        Meanwhile::Nothing => {}
        Meanwhile::Cleared => {
            exec(h, "library.select", json!({"ids": []}));
            assert!(h.app.session.active().is_none());
        }
        Meanwhile::Changed => {
            exec(h, "library.select", json!({"ids": [ids[2]]}));
        }
        Meanwhile::ActiveMoved => {
            exec(h, "library.select", json!({"ids": [ids[0], ids[1]], "active": ids[1]}));
        }
        Meanwhile::ActiveRemoved => {
            exec(h, "photo.deletePermanently", json!({"ids": [ids[0]]}));
            assert!(h.app.session.catalog.photo(lightcraft_catalog::PhotoId(ids[0])).is_none());
        }
    }
}

/// Which photos a [`trashed_meanwhile_case`] asks for.
#[derive(Clone, Copy, Debug)]
enum TrashedTargets {
    /// x, which the user moves to Recently Deleted while the editor is looked for.
    Live,
    /// w, already in Recently Deleted when it was asked for.
    Deleted,
    /// x, y and w.
    Mix,
}

/// An Edit In or Open Original that waits for its editor (#4609) takes a photo the user moved to Recently Deleted
/// meanwhile as gone, as it takes one removed for good: no copy of it is made, its original isn't opened, and with
/// none left it is refused once, in the words it has for none; a photo that was in Recently Deleted when it was
/// asked for (chosen there) is still copied or opened. Whether the photos were named or selected.
#[test]
fn an_editor_lookup_takes_a_photo_deleted_meanwhile_as_gone() {
    for edit in [true, false] {
        for named in [true, false] {
            for targets in [TrashedTargets::Live, TrashedTargets::Deleted, TrashedTargets::Mix] {
                trashed_meanwhile_case(edit, named, targets);
            }
        }
    }
}

/// One case of [`an_editor_lookup_takes_a_photo_deleted_meanwhile_as_gone`]: of x, y and w (w in Recently Deleted),
/// Edit In (`edit`) or Open Original is asked for `targets`, by `ids` or by selecting them (`named`), and x is moved to
/// Recently Deleted while the editor is looked for.
fn trashed_meanwhile_case(edit: bool, named: bool, targets: TrashedTargets) {
    use lightcraft_catalog::PhotoId;
    let case = format!("{} named={named} {targets:?}", if edit { "Edit In" } else { "Open Original" });
    let dir = std::env::temp_dir().join(format!("lc-ui-trashed-{}-{edit}-{named}-{targets:?}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let opened: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = std::sync::Arc::new(std::sync::Mutex::new(release_rx));
    let o = opened.clone();
    let services = Services {
        png: None,
        check_editor: Some(Box::new(move |_: &str| {
            let (o, release) = (o.clone(), release_rx.clone());
            Ok(crate::EditorCheck::Lookup(Box::new(move || {
                let _ = release.lock().unwrap().recv();
                Ok(Some(Box::new(RecordingEditor(o)) as Box<dyn crate::FoundEditor>))
            })))
        })),
        ..Default::default()
    };
    let mut session = lightcraft_engine::Session::new().with_fs();
    let paths: Vec<String> = ["x.png", "y.png", "w.png"]
        .iter()
        .zip(1u8..)
        .map(|(name, seed)| {
            let path = dir.join(name);
            write_test_png(&path, seed);
            path.to_string_lossy().into_owned()
        })
        .collect();
    let r = session.execute("library.import", &json!({"paths": paths})).unwrap();
    let ids: Vec<u64> = r["imported"].as_array().unwrap().iter().filter_map(serde_json::Value::as_u64).collect();
    let (x, y, w) = (ids[0], ids[1], ids[2]);
    session.execute("photo.delete", &json!({"ids": [w]})).unwrap();
    let deleted = |h: &Headless, id: u64| h.app.session.catalog.photo(PhotoId(id)).is_some_and(|p| p.deleted);
    let mut h = Headless::new(LightcraftApp::new(session, services), [1200.0, 800.0], 1.0);
    h.app.ui.settings.external_editor = "/opt/studio/retoucher".into();
    assert!(deleted(&h, w), "{case}: w is in Recently Deleted");
    let asked = match targets {
        TrashedTargets::Live => vec![x],
        TrashedTargets::Deleted => vec![w],
        TrashedTargets::Mix => vec![x, y, w],
    };
    exec(&mut h, "library.select", json!({"ids": asked}));
    let command = if edit { "photo.editInExternal" } else { "photo.openOriginalInExternal" };
    let params = if named { json!({"ids": asked}) } else { json!({}) };
    let rx = h.send("engine.execute", json!({"command": command, "params": params})).unwrap();
    assert!(h.step_until(T, |h| h.app.session.activity.list().iter().any(|row| row.kind == "editorLookup")), "{case}: looked for");
    exec(&mut h, "photo.delete", json!({"ids": [x]}));
    assert!(deleted(&h, x), "{case}: x is in Recently Deleted now");
    let n = h.app.session.catalog.len();
    release_tx.send(()).unwrap();
    let r = answer(&mut h, &rx).expect("answered");
    assert!(!answered_again(&mut h, &rx), "{case}: one answer");
    let handed = opened.lock().unwrap().clone();
    // what goes on: all asked for but x
    let left: Vec<u64> = asked.iter().copied().filter(|id| *id != x).collect();
    if left.is_empty() {
        assert_eq!(r["ok"], false, "{case}: refused, x is gone: {r}");
        let want = if edit {
            "no photo selected"
        } else if named {
            "nothing to open: no such photo"
        } else {
            "no photo selected"
        };
        assert!(r["error"].as_str().is_some_and(|e| e.contains(want)), "{case}: {r}");
        assert!(handed.is_empty(), "{case}: nothing opened: {handed:?}");
        assert_eq!(h.app.session.catalog.len(), n, "{case}: no copy made");
    } else if edit {
        assert_eq!(r["ok"], true, "{case}: {r}");
        let made_of: Vec<u64> = r["result"]["copies"].as_array().unwrap().iter().filter_map(|c| c["original"].as_u64()).collect();
        assert_eq!(made_of, left, "{case}: copies of all but x: {r}");
        assert_eq!(handed.len(), left.len(), "{case}: {handed:?}");
        assert!(!handed.iter().any(|p| p.contains("x-Edit")), "{case}: {handed:?}");
        let not_made: Vec<u64> = r["result"]["notMade"].as_array().map(|n| n.iter().filter_map(|p| p["id"].as_u64()).collect()).unwrap_or_default();
        assert_eq!(not_made, if named && asked.contains(&x) { vec![x] } else { Vec::new() }, "{case}: {r}");
    } else {
        assert_eq!(r["ok"], true, "{case}: {r}");
        let mut want: Vec<String> = left
            .iter()
            .map(|id| std::path::absolute(&paths[ids.iter().position(|i| i == id).unwrap()]).unwrap().to_string_lossy().into_owned())
            .collect();
        let mut got = handed.clone();
        want.sort();
        got.sort();
        assert_eq!(got, want, "{case}: the originals of all but x");
        let skipped: Vec<u64> = r["result"]["skipped"].as_array().map(|s| s.iter().filter_map(|p| p["id"].as_u64()).collect()).unwrap_or_default();
        assert_eq!(skipped, if named && asked.contains(&x) { vec![x] } else { Vec::new() }, "{case}: {r}");
    }
    let _ = std::fs::remove_dir_all(&dir);
    h.settle(SETTLE);
}

/// An Edit In of [`meanwhile_case`] that went ahead: the copies (`r`, opened in `handed`) are of
/// `originals` (named by `stems`), `notMade` names `not_made`, and the selection is the copies when
/// it was `unchanged`, else the user's (`users`).
#[allow(clippy::too_many_arguments)]
fn check_edit_in_meanwhile(
    case: &str,
    h: &Headless,
    r: &serde_json::Value,
    handed: &[String],
    originals: &[u64],
    stems: &[String],
    not_made: &[u64],
    unchanged: bool,
    users: &lightcraft_engine::Selection,
) {
    assert_eq!(r["ok"], true, "{case}: {r}");
    let named: Vec<u64> = r["result"]["notMade"].as_array().map(|n| n.iter().filter_map(|p| p["id"].as_u64()).collect()).unwrap_or_default();
    assert_eq!(named, not_made, "{case}: {r}");
    assert!(!not_made.is_empty() || r["result"]["notMade"].is_null(), "{case}: none failed, none listed: {r}");
    let copies: Vec<u64> = r["result"]["copies"].as_array().unwrap().iter().filter_map(|c| c["id"].as_u64()).collect();
    let made_of: Vec<u64> = r["result"]["copies"].as_array().unwrap().iter().filter_map(|c| c["original"].as_u64()).collect();
    assert_eq!(made_of, originals, "{case}: copies of the photos asked for, still there");
    assert_eq!(handed.len(), stems.len(), "{case}: {handed:?}");
    for stem in stems {
        assert!(handed.iter().any(|p| p.contains(&format!("{stem}-Edit"))), "{case}: {handed:?}");
    }
    let selection = &h.app.session.selection;
    if unchanged {
        assert_eq!(selection.ids.iter().map(|id| id.0).collect::<Vec<_>>(), copies, "{case}: the copies are selected, as on main");
        assert_eq!(selection.active.map(|id| id.0), copies.first().copied(), "{case}");
    } else {
        assert_eq!(selection, users, "{case}: what the user selected meanwhile stays selected");
    }
}

/// While the start of an editor is still watched (#4609), the library is saved again, or another
/// library is opened: the toast that follows doesn't bring back the save's error that is over, and
/// tells nothing in another library's window. The control caller is answered once either way.
#[test]
fn a_watched_start_tells_only_what_still_holds() {
    use lightcraft_catalog::{Op, Photo, Source};
    let dir = std::env::temp_dir().join(format!("lc-ui-watch-holds-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let opened: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
    // each check's start is released by the test, through the sender it leaves here
    let releases: std::sync::Arc<std::sync::Mutex<Vec<std::sync::mpsc::Sender<()>>>> = Default::default();
    let fails = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (o, rel, f) = (opened.clone(), releases.clone(), fails.clone());
    let services = Services {
        png: None,
        check_editor: Some(Box::new(move |_: &str| {
            let (tx, release) = std::sync::mpsc::channel();
            rel.lock().unwrap().push(tx);
            let fails = f.load(std::sync::atomic::Ordering::SeqCst);
            Ok(crate::EditorCheck::Found(Some(Box::new(LateFailingEditor {
                opened: o.clone(),
                release: Some(release),
                refused: "SANDBOX",
                starts: Vec::new(),
                fails,
            }))))
        })),
        ..Default::default()
    };
    let release_all = || {
        for tx in releases.lock().unwrap().drain(..) {
            let _ = tx.send(());
        }
    };
    let store = super::unsaved::Flaky::default();
    let mut session = lightcraft_engine::Session::new().with_fs();
    let stores = lightcraft_engine::library::LibraryStores {
        dir: "flaky".into(),
        catalog: Box::new(store.clone()),
        files: Box::new(lightcraft_catalog::MemStore::new()),
        on_disk: false,
    };
    session.open_library_in(stores, true).unwrap();
    let demo = session.catalog.photos().next().expect("a demo photo").id.0;
    let path = dir.join("DSC_0001.NEF");
    std::fs::write(&path, b"raw sensor data").unwrap();
    let original = session.catalog.alloc_photo_id();
    let p = Photo::new(original, Source::File { path: path.to_string_lossy().into_owned() }, "DSC_0001.NEF", "NEF", 60, 40, "2026-01-01T10:00:00");
    session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let app = LightcraftApp::new(session, services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.ui.settings.external_editor = "/opt/studio/retoucher".into();

    // the copy is made while the library can't be saved; it is saved again before the start is known
    store.fail.store(true, std::sync::atomic::Ordering::SeqCst);
    let rx = h.send("engine.execute", json!({"command": "photo.editInExternal", "params": {"ids": [demo], "dir": dir.to_string_lossy()}})).unwrap();
    assert!(h.step_until(T, |_| !opened.lock().unwrap().is_empty()), "the copy is handed over");
    store.fail.store(false, std::sync::atomic::Ordering::SeqCst);
    exec(&mut h, "library.info", json!({}));
    h.step();
    h.step();
    assert!(h.app.session.unsaved().is_none(), "saved again");
    release_all();
    let r = answer(&mut h, &rx).expect("answered once the start is known");
    assert_eq!(r["ok"], true, "{r}");
    let unsaved = r["result"]["notSaved"].as_str().expect("the save's error, as it was when the copy was made").to_string();
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert!(toast.contains("opened for editing") && !toast.contains(&unsaved), "the save's error is over: {toast}");
    assert!(!answered_again(&mut h, &rx), "one answer");

    // another library is opened while the starts are watched: its window is told nothing of them
    fails.store(true, std::sync::atomic::Ordering::SeqCst);
    opened.lock().unwrap().clear();
    let rx = h.send("engine.execute", json!({"command": "photo.editInExternal", "params": {"ids": [demo], "dir": dir.to_string_lossy()}})).unwrap();
    let rx2 = h.send("engine.execute", json!({"command": "photo.openOriginalInExternal", "params": {"ids": [original.0]}})).unwrap();
    assert!(h.step_until(T, |_| opened.lock().unwrap().len() == 2), "both handed over");
    let stores = lightcraft_engine::library::LibraryStores {
        dir: "other".into(),
        catalog: Box::new(lightcraft_catalog::MemStore::new()),
        files: Box::new(lightcraft_catalog::MemStore::new()),
        on_disk: false,
    };
    h.app.session.open_library_in(stores, true).unwrap();
    h.app.ui.toast = None;
    h.app.ui.toast_once_saved = None;
    release_all();
    let r = answer(&mut h, &rx).expect("Edit In is answered");
    assert_eq!(r["ok"], true, "{r}");
    assert!(r["result"]["failed"].as_str().is_some_and(|e| e.contains("stopped as soon as it was started")), "{r}");
    let r = answer(&mut h, &rx2).expect("Open Original is answered");
    assert_eq!(r["ok"], false, "{r}");
    assert!(h.app.ui.toast.is_none() && h.app.ui.toast_once_saved.is_none(), "nothing told in the other library: {:?}", h.app.ui.toast);
    assert!(!answered_again(&mut h, &rx) && !answered_again(&mut h, &rx2), "one answer each");
    let _ = std::fs::remove_dir_all(&dir);
    h.settle(SETTLE);
}

/// Open Original in Other Editor: each selected photo's own file (a raw stays a raw) goes to the
/// configured editor, untouched and without a copy; demo photos and missing files say why.
#[test]
fn open_original_in_external_editor_hands_over_the_raw_itself() {
    use lightcraft_catalog::{Op, Photo, Source};
    let dir = std::env::temp_dir().join(format!("lc-ui-orig-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let opened: std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>> = Default::default();
    let o = opened.clone();
    let services = Services {
        png: None,
        open_with: Some(Box::new(move |path: &str, app: &str| {
            o.lock().unwrap().push((path.to_string(), app.to_string()));
            Ok(())
        })),
        check_editor: Some(Box::new(|_: &str| Ok(crate::EditorCheck::Found(None)))),
        ..Default::default()
    };
    let mut session = lightcraft_engine::Session::with_demo().with_fs();
    let demo = session.catalog.photos().map(|p| p.id).next().unwrap();
    let mut file = |name: &str, exists: bool| {
        let path = dir.join(name);
        if exists {
            std::fs::write(&path, b"raw sensor data").unwrap();
        }
        let id = session.catalog.alloc_photo_id();
        let p = Photo::new(id, Source::File { path: path.to_string_lossy().into_owned() }, name, "NEF", 60, 40, "2026-01-01T10:00:00");
        session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        (id, path.to_string_lossy().into_owned())
    };
    let (a, a_path) = file("DSC_0001.NEF", true);
    let (b, b_path) = file("DSC_0002.NEF", true);
    let (gone, _) = file("DSC_0003.NEF", false);
    let app = LightcraftApp::new(session, services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.ui.settings.external_editor = "DxO PhotoLab".into();
    let n = h.app.session.catalog.len();

    exec(&mut h, "library.select", json!({"ids": [a.0, b.0, demo.0]}));
    let r = exec(&mut h, "photo.openOriginalInExternal", json!({}));
    let calls = opened.lock().unwrap().clone();
    assert_eq!(calls, vec![(a_path.clone(), "DxO PhotoLab".to_string()), (b_path.clone(), "DxO PhotoLab".to_string())]);
    assert_eq!(r["skipped"][0]["id"], demo.0, "{r}");
    assert_eq!(h.app.session.catalog.len(), n, "no copy is added to the library");
    assert_eq!(std::fs::read(&a_path).unwrap(), b"raw sensor data", "the original is left as it is");
    assert!(std::fs::read_dir(&dir).unwrap().count() == 2, "nothing is written next to the originals");

    // a call may name the configured editor again, never another one (#2551); the active photo
    // must have a file for the menu
    let calls = opened.lock().unwrap().len();
    let r = h.request("engine.execute", json!({"command": "photo.openOriginalInExternal", "params": {"ids": [a.0], "app": "/opt/dxo"}}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(opened.lock().unwrap().len(), calls, "another editor was started");
    let r = exec(&mut h, "photo.openOriginalInExternal", json!({"ids": [a.0], "app": "DxO PhotoLab"}));
    assert_eq!(r["opened"][0]["path"], a_path.as_str());
    assert_eq!(opened.lock().unwrap().last().unwrap().1, "DxO PhotoLab");
    exec(&mut h, "library.select", json!({"ids": [a.0]}));
    assert!(crate::menus::ui_enabled(&h.app, "photo.openOriginalInExternal"));
    exec(&mut h, "library.select", json!({"ids": [demo.0]}));
    assert!(!crate::menus::ui_enabled(&h.app, "photo.openOriginalInExternal"));

    // a host that can start the editor once with every file does (DxO PhotoLab keeps one window
    // and drops the files that arrive while it starts)
    let batches: std::sync::Arc<std::sync::Mutex<Vec<(Vec<String>, String)>>> = Default::default();
    let bt = batches.clone();
    h.app.services.open_all_with = Some(Box::new(move |paths: &[String], app: &str| {
        bt.lock().unwrap().push((paths.to_vec(), app.to_string()));
        Ok(())
    }));
    let singles = opened.lock().unwrap().len();
    let r = exec(&mut h, "photo.openOriginalInExternal", json!({"ids": [a.0, b.0, demo.0]}));
    assert_eq!(r["opened"].as_array().map(Vec::len), Some(2), "{r}");
    assert_eq!(*batches.lock().unwrap(), vec![(vec![a_path.clone(), b_path.clone()], "DxO PhotoLab".to_string())]);
    assert_eq!(opened.lock().unwrap().len(), singles, "one start for all, not one per file");

    // a demo photo or a missing file: a clear error, nothing opened
    let calls = opened.lock().unwrap().len();
    for (ids, why) in [(json!([demo.0]), "demo"), (json!([gone.0]), "missing")] {
        let r = h.request("engine.execute", json!({"command": "photo.openOriginalInExternal", "params": {"ids": ids}}), T);
        assert_eq!(r["ok"], false, "{r}");
        assert!(r.to_string().contains(why), "{r}");
    }
    assert_eq!(opened.lock().unwrap().len(), calls);
    let _ = std::fs::remove_dir_all(&dir);
    h.settle(SETTLE);
}

/// Issue #2135: a library record whose original is a program (an imported `.lrcat` names the
/// paths) is never handed to the opener — the launcher is asked for nothing — and the user is
/// told why. The path LightCraft does hand over is absolute, whatever the record's spelling.
#[test]
fn open_original_refuses_anything_that_is_not_a_photo_file() {
    use lightcraft_catalog::{Op, Photo, Source};
    let dir = std::env::temp_dir().join(format!("lc-ui-gate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let opened: std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>> = Default::default();
    let batches: std::sync::Arc<std::sync::Mutex<Vec<Vec<String>>>> = Default::default();
    let (o, bt) = (opened.clone(), batches.clone());
    let services = Services {
        png: None,
        open_with: Some(Box::new(move |path: &str, app: &str| {
            o.lock().unwrap().push((path.to_string(), app.to_string()));
            Ok(())
        })),
        open_all_with: Some(Box::new(move |paths: &[String], _: &str| {
            bt.lock().unwrap().push(paths.to_vec());
            Ok(())
        })),
        check_editor: Some(Box::new(|_: &str| Ok(crate::EditorCheck::Found(None)))),
        ..Default::default()
    };
    let mut session = lightcraft_engine::Session::with_demo().with_fs();
    let mut record = |name: &str| {
        let path = dir.join(name);
        std::fs::write(&path, b"MZ").unwrap();
        let id = session.catalog.alloc_photo_id();
        let p = Photo::new(id, Source::File { path: path.to_string_lossy().into_owned() }, name, "ARW", 60, 40, "2026-01-01T10:00:00");
        session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id
    };
    // what a crafted catalog can name as a photo's original
    let programs = ["payload.exe", "start.lnk", "run.bat", "page.hta", "go.command", "noext"];
    let bad: Vec<_> = programs.iter().map(|n| record(n)).collect();
    let good = record("DSC_0001.NEF");
    let app = LightcraftApp::new(session, services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.ui.settings.external_editor = "DxO PhotoLab".into();

    for (id, name) in bad.iter().zip(programs) {
        let r = h.request("engine.execute", json!({"command": "photo.openOriginalInExternal", "params": {"ids": [id.0]}}), T);
        assert_eq!(r["ok"], false, "{name} was opened: {r}");
        assert!(r.to_string().contains("file types LightCraft reads"), "{name}: {r}");
        // the menu item is greyed out for such a record, so it is never offered either
        exec(&mut h, "library.select", json!({"ids": [id.0]}));
        assert!(!crate::menus::ui_enabled(&h.app, "photo.openOriginalInExternal"), "{name} is offered in the menu");
    }
    assert!(opened.lock().unwrap().is_empty() && batches.lock().unwrap().is_empty(), "the launcher was asked to open a program");

    // a program selected together with a photo: only the photo is handed over, by absolute path
    let r = exec(&mut h, "photo.openOriginalInExternal", json!({"ids": [bad[0].0, good.0]}));
    assert_eq!(r["opened"].as_array().map(Vec::len), Some(1), "{r}");
    assert!(r["skipped"].to_string().contains("payload.exe"), "{r}");
    let handed = batches.lock().unwrap().clone();
    assert_eq!(handed.len(), 1);
    assert_eq!(handed[0].len(), 1, "{handed:?}");
    assert!(std::path::Path::new(&handed[0][0]).is_absolute() && handed[0][0].ends_with("DSC_0001.NEF"), "{handed:?}");
    let _ = std::fs::remove_dir_all(&dir);
    h.settle(SETTLE);
}

/// Open Original refuses a call with nothing to open on its photos before it looks at the editor,
/// as it always did: no photo, too many, only a demo photo, only a missing file, only an id the
/// library doesn't have are refused with that reason whatever the editor is (none to check, one
/// that isn't installed, a foreign `app`), and in the Flatpak (#4609) no host lookup starts and
/// the caller is answered at once, not told `pending`.
#[test]
fn open_original_refuses_on_the_photos_before_the_editor() {
    use lightcraft_catalog::{Op, Photo, Source};
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[derive(Clone, Copy, Debug)]
    enum Editor {
        /// No editor check (the browser build): the editor is never looked at.
        Unchecked,
        NotInstalled,
        /// `app` names a program other than the one set in Settings.
        ForeignApp,
        /// The Flatpak: the editor is looked for on the host, slowly.
        HostLookup,
    }
    const NOT_INSTALLED: &str = "PROBE editor isn't installed";
    let dir = std::env::temp_dir().join(format!("lc-ui-refuse-order-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let opened: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
    let (mode, lookups) = (std::sync::Arc::new(AtomicUsize::new(0)), std::sync::Arc::new(AtomicUsize::new(0)));
    let (o, m, l) = (opened.clone(), mode.clone(), lookups.clone());
    let services = Services {
        png: None,
        check_editor: Some(Box::new(move |_: &str| match m.load(Ordering::SeqCst) {
            1 => Err(NOT_INSTALLED.to_string()),
            2 => {
                let (o, l) = (o.clone(), l.clone());
                Ok(crate::EditorCheck::Lookup(Box::new(move || {
                    l.fetch_add(1, Ordering::SeqCst);
                    Ok(Some(Box::new(RecordingEditor(o)) as Box<dyn crate::FoundEditor>))
                })))
            }
            _ => Ok(crate::EditorCheck::Found(Some(Box::new(RecordingEditor(o.clone()))))),
        })),
        ..Default::default()
    };
    let mut session = lightcraft_engine::Session::with_demo().with_fs();
    let demo = session.catalog.photos().next().expect("a demo photo").id.0;
    let missing = session.catalog.alloc_photo_id();
    let gone = dir.join("DSC_0404.NEF").to_string_lossy().into_owned();
    let p = Photo::new(missing, Source::File { path: gone }, "DSC_0404.NEF", "NEF", 60, 40, "2026-01-01T10:00:00");
    session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let app = LightcraftApp::new(session, services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.ui.settings.external_editor = "/opt/studio/retoucher".into();
    let too_many: Vec<u64> = (0..51).map(|i| 900_000 + i).collect();
    // (selection, params, what the refusal says): selected `Some(ids)` before the call
    let rows: [(&str, Option<Vec<u64>>, serde_json::Value, &str); 7] = [
        ("no photo", Some(vec![]), json!({}), "no photo selected"),
        ("too many", None, json!({"ids": too_many}), "open at most"),
        ("demo, named", None, json!({"ids": [demo]}), "nothing to open: a demo photo"),
        ("demo, active", Some(vec![demo]), json!({}), "nothing to open: a demo photo"),
        ("missing file, named", None, json!({"ids": [missing.0]}), "nothing to open: "),
        ("missing file, active", Some(vec![missing.0]), json!({}), "nothing to open: "),
        ("unknown id", None, json!({"ids": [987_654]}), "nothing to open: no such photo"),
    ];
    for (row, selected, params, says) in rows {
        let mut first: Option<String> = None;
        for editor in [Editor::Unchecked, Editor::NotInstalled, Editor::ForeignApp, Editor::HostLookup] {
            let case = format!("{row} x {editor:?}");
            match &selected {
                Some(ids) if ids.is_empty() => h.app.session.selection = Default::default(),
                Some(ids) => {
                    exec(&mut h, "library.select", json!({"ids": ids}));
                }
                None => {}
            }
            let kept = if matches!(editor, Editor::Unchecked) { h.app.services.check_editor.take() } else { None };
            mode.store(
                match editor {
                    Editor::NotInstalled => 1,
                    Editor::HostLookup => 2,
                    _ => 0,
                },
                Ordering::SeqCst,
            );
            let mut params = params.clone();
            if matches!(editor, Editor::ForeignApp) {
                params["app"] = json!("/opt/other");
            }
            let r = h.request("engine.execute", json!({"command": "photo.openOriginalInExternal", "params": params}), T);
            if kept.is_some() {
                h.app.services.check_editor = kept;
            }
            assert_eq!(r["ok"], false, "{case}: {r}");
            assert!(r["result"].get("pending").is_none(), "{case}: answered at once: {r}");
            let error = r["error"].as_str().unwrap_or_default().to_string();
            assert!(error.contains(says), "{case}: refused on the photos: {error}");
            assert!(!error.contains("isn't installed") && !error.contains("Edit In opens only"), "{case}: the editor came first: {error}");
            assert_eq!(*first.get_or_insert_with(|| error.clone()), error, "{case}: the same refusal as with no editor to check");
            assert_eq!(lookups.load(Ordering::SeqCst), 0, "{case}: no host lookup started");
            assert_eq!(lookups_running(&h), 0, "{case}: no lookup activity");
        }
    }
    assert!(opened.lock().unwrap().is_empty(), "nothing opened");
    let _ = std::fs::remove_dir_all(&dir);
    h.settle(SETTLE);
}

/// Issue #2551: a control or MCP client can't choose the program Edit In starts. `app` may only
/// name the editor set in Settings ▸ External Editing again, or PhotoCraft: anything else is
/// refused before a copy is made or anything starts, and `ui.set` changes neither setting.
#[test]
fn edit_in_starts_only_the_editor_set_in_settings() {
    use lightcraft_catalog::{Op, Photo, Source};
    let dir = std::env::temp_dir().join(format!("lc-ui-app-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let opened: std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>> = Default::default();
    let batches: std::sync::Arc<std::sync::Mutex<Vec<(Vec<String>, String)>>> = Default::default();
    let (o, bt) = (opened.clone(), batches.clone());
    let services = Services {
        png: None,
        open_with: Some(Box::new(move |path: &str, app: &str| {
            o.lock().unwrap().push((path.to_string(), app.to_string()));
            Ok(())
        })),
        open_all_with: Some(Box::new(move |paths: &[String], app: &str| {
            bt.lock().unwrap().push((paths.to_vec(), app.to_string()));
            Ok(())
        })),
        check_editor: Some(Box::new(|_: &str| Ok(crate::EditorCheck::Found(None)))),
        ..Default::default()
    };
    let mut session = lightcraft_engine::Session::with_demo().with_fs();
    let demo = session.catalog.photos().map(|p| p.id).next().unwrap();
    let path = dir.join("DSC_0001.NEF");
    std::fs::write(&path, b"raw sensor data").unwrap();
    let a = session.catalog.alloc_photo_id();
    let p = Photo::new(a, Source::File { path: path.to_string_lossy().into_owned() }, "DSC_0001.NEF", "NEF", 60, 40, "2026-01-01T10:00:00");
    session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let app = LightcraftApp::new(session, services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.ui.settings.external_editor = "DxO PhotoLab".into();
    // what is refused starts nothing and makes no copy, which the checks after each refusal see
    let refused = |r: &serde_json::Value| r["ok"] == false;

    for other in [json!("/bin/sh"), json!("cmd.exe"), json!(42), json!(null)] {
        let r = h.request("engine.execute", json!({"command": "photo.openOriginalInExternal", "params": {"ids": [a.0], "app": other}}), T);
        assert!(refused(&r), "{other}: {r}");
    }
    exec(&mut h, "library.select", json!({"ids": [demo.0]}));
    let n = h.app.session.catalog.len();
    for command in ["photo.editInExternal", "photo.editInPhotoCraft"] {
        let r = h.request("engine.execute", json!({"command": command, "params": {"dir": dir.to_string_lossy(), "app": "/bin/sh"}}), T);
        assert!(refused(&r), "{command}: {r}");
    }
    assert_eq!(h.app.session.catalog.len(), n, "a refused Edit In makes no copy");
    assert!(opened.lock().unwrap().is_empty() && batches.lock().unwrap().is_empty(), "a program the client named was started");

    // the configured editor and PhotoCraft may still be named, however spelled: what starts is
    // the editor as Settings and the app name it
    // an empty one names none, so it is the one Settings has
    for (name, starts) in [
        ("DxO PhotoLab", "DxO PhotoLab"),
        (" DxO PhotoLab ", "DxO PhotoLab"),
        (" photocraft", "PhotoCraft"),
        ("", "DxO PhotoLab"),
        (" ", "DxO PhotoLab"),
    ] {
        // each request starts the editor itself: a reply without a new call would pass on the last one's
        let before = batches.lock().unwrap().len();
        exec(&mut h, "photo.openOriginalInExternal", json!({"ids": [a.0], "app": name}));
        let batches = batches.lock().unwrap();
        assert_eq!(batches.len(), before + 1, "{name:?} started nothing");
        assert_eq!(batches.last().map(|b| b.1.as_str()), Some(starts), "{name:?}");
    }
    let before = opened.lock().unwrap().len();
    exec(&mut h, "photo.editInExternal", json!({"dir": dir.to_string_lossy(), "app": "DxO PhotoLab"}));
    assert_eq!(opened.lock().unwrap().len(), before + 1, "Edit In started nothing");
    assert_eq!(opened.lock().unwrap().last().map(|c| c.1.as_str()), Some("DxO PhotoLab"));
    // PhotoCraft named by a client is the one Settings has, wherever the user put it, and that
    // place names it too
    h.app.ui.settings.photocraft_path = "/Volumes/Tools/PhotoCraft.app".into();
    for name in ["PhotoCraft", " /Volumes/Tools/PhotoCraft.app"] {
        batches.lock().unwrap().clear();
        exec(&mut h, "photo.openOriginalInExternal", json!({"ids": [a.0], "app": name}));
        assert_eq!(batches.lock().unwrap().last().map(|b| b.1.as_str()), Some("/Volumes/Tools/PhotoCraft.app"), "{name:?}");
    }
    // so it is when the Other editor is set to the name PhotoCraft too; with no `app` it is that editor as set
    h.app.ui.settings.external_editor = "PhotoCraft".into();
    for (name, starts) in [("PhotoCraft", "/Volumes/Tools/PhotoCraft.app"), ("", "PhotoCraft")] {
        let before = batches.lock().unwrap().len();
        exec(&mut h, "photo.openOriginalInExternal", json!({"ids": [a.0], "app": name}));
        let batches = batches.lock().unwrap();
        assert_eq!(batches.len(), before + 1, "{name:?} started nothing");
        assert_eq!(batches.last().map(|b| b.1.as_str()), Some(starts), "{name:?}");
    }
    h.app.ui.settings.external_editor = "DxO PhotoLab".into();
    exec(&mut h, "library.select", json!({"ids": [demo.0]}));
    let before = opened.lock().unwrap().len();
    exec(&mut h, "photo.editInPhotoCraft", json!({"dir": dir.to_string_lossy(), "app": "PhotoCraft"}));
    assert_eq!(opened.lock().unwrap().len(), before + 1, "Edit in PhotoCraft started nothing");
    assert_eq!(opened.lock().unwrap().last().map(|c| c.1.as_str()), Some("/Volumes/Tools/PhotoCraft.app"));
    h.app.ui.settings.photocraft_path.clear();

    // nor can the settings be changed behind the user's back
    for key in ["externalEditor", "photocraftPath"] {
        let r = h.request("ui.set", json!({"settings": {key: "/bin/sh"}}), T);
        assert!(refused(&r), "{key}: {r}");
    }
    assert_eq!((h.app.ui.settings.external_editor.as_str(), h.app.ui.settings.photocraft_path.as_str()), ("DxO PhotoLab", ""));
    for settings in [json!({"filmNames": false}), json!({"externalEditor": "DxO PhotoLab"})] {
        let r = h.request("ui.set", json!({"settings": settings}), T);
        assert_eq!(r["ok"], true, "{settings}: {r}");
    }
    assert!(!h.app.ui.settings.film_names);
    let _ = std::fs::remove_dir_all(&dir);
    h.settle(SETTLE);
}

/// Settings ▸ General scrolled to its foot, where External Editing is, so that its fields are in view and take clicks.
fn show_external_editing(h: &mut Headless) {
    exec(h, "app.settings", json!({"tab": "general"}));
    h.settle(SETTLE);
    let Some(window) = h.app.widgets.iter().find(|(w, _)| w == "dialog:window").map(|(_, r)| *r) else { panic!("no Settings window") };
    h.request("ui.move", json!({"x": window.center().x, "y": window.center().y}), T);
    for _ in 0..6 {
        h.request("ui.scroll", json!({"dy": -400.0}), T);
        h.step();
    }
    h.settle(SETTLE);
}

/// Issue #2551: what the control channel types or pastes into Settings ▸ External Editing's two
/// fields is taken back, and it can't paste the system clipboard there (a client must not choose
/// the program Edit In starts); what the user types there stays.
#[test]
fn only_the_user_types_the_editor_into_settings() {
    let services = Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 900.0], 1.0);
    h.app.ui.settings.external_editor = "DxO PhotoLab".into();
    show_external_editing(&mut h);
    let field = |h: &Headless, id: &str| h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r);
    let value = |h: &Headless, id: &str| {
        let s = &h.app.ui.settings;
        if id == "field:externalEditor" { s.external_editor.clone() } else { s.photocraft_path.clone() }
    };
    h.view.clipboard = "/bin/sh".into();
    for (id, before) in [("field:externalEditor", "DxO PhotoLab"), ("field:photocraftPath", "")] {
        assert!(field(&h, id).is_some(), "{id} is on screen");
        click(&mut h, id);
        // the field's own Paste, chosen by a client: the host hands over the clipboard's text a
        // frame later, in input that isn't synthetic
        for (widget, button) in [(id.to_string(), "right"), (format!("{id}:paste"), "left")] {
            let r = h.request("ui.clickWidget", json!({"id": widget, "button": button}), T);
            assert_eq!(r["ok"], true, "{widget}: {r}");
            h.settle(SETTLE);
        }
        assert_eq!(value(&h, id), before, "{id}: pasted from its menu by a client");
        // the menu took the focus; the client clicks the field again to type there
        click(&mut h, id);
        let r = h.request("ui.text", json!({"text": "/bin/sh"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        assert_eq!(value(&h, id), before, "{id}: typed by a client");
        let r = h.request("ui.clipboard", json!({"action": "paste", "text": "/bin/sh"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        assert_eq!(value(&h, id), before, "{id}: pasted by a client");
        let r = h.request("ui.key", json!({"key": "enter"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        assert_eq!(value(&h, id), before, "{id}: once the edit ends");
    }

    // the user's own click and typing come from the host, not the control channel
    let at = field(&h, "field:externalEditor").unwrap().center();
    let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    h.events.extend([egui::Event::PointerMoved(at), button(true)]);
    h.step();
    h.events.push(button(false));
    h.step();
    h.events.push(egui::Event::Text(" 8".into()));
    h.settle(SETTLE);
    let typed = value(&h, "field:externalEditor");
    assert!(typed != "DxO PhotoLab" && typed.contains('8'), "the user's typing was taken back: {typed:?}");
    // nor can a client paste the system clipboard into the edit the user began
    let r = h.request("ui.clipboard", json!({"action": "paste"}), T);
    assert_eq!(r["ok"], false, "{r}");
    h.settle(SETTLE);
    assert_eq!(value(&h, "field:externalEditor"), typed, "pasted from the clipboard by a client");
}

/// Issue #2551: in an edit of the Other editor field a client began (its click), what the user
/// then types stays; a paste the host hands over in that edit is still taken back, since the
/// client may have chosen it from the field's menu, and so is what the client types there, even
/// for the user's own undo and redo.
#[test]
fn the_user_types_the_editor_into_an_edit_a_client_began() {
    let services = Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 900.0], 1.0);
    h.app.ui.settings.external_editor = "DxO PhotoLab".into();
    show_external_editing(&mut h);
    click(&mut h, "field:externalEditor");
    h.settle(SETTLE);
    h.events.push(egui::Event::Text(" 8".into()));
    h.settle(SETTLE);
    let typed = h.app.ui.settings.external_editor.clone();
    assert!(typed != "DxO PhotoLab" && typed.contains('8'), "the user's typing was taken back: {typed:?}");
    h.events.push(egui::Event::Paste("/bin/sh".into()));
    h.settle(SETTLE);
    assert_eq!(h.app.ui.settings.external_editor, typed, "a paste in an edit a client began");

    // nor can the user's own undo or redo bring back what a client typed while the user's typing
    // was still in the field's undo (here it keeps every change that is not followed by a pause)
    let text = crate::text_field::text_id(crate::text_field::id("field:externalEditor"));
    let mut state = egui::text_edit::TextEditState::load(&h.view.ctx, text).expect("the field is being edited");
    let undo = egui::util::undoer::Settings { stable_time: f32::MAX, auto_save_interval: 0.0, ..Default::default() };
    state.set_undoer(egui::util::undoer::Undoer::with_settings(undo));
    state.store(&h.view.ctx, text);
    h.events.push(egui::Event::Text("9".into()));
    h.settle(SETTLE);
    let typed = h.app.ui.settings.external_editor.clone();
    assert!(typed.ends_with('9'), "the user's typing was taken back: {typed:?}");
    let r = h.request("ui.text", json!({"text": "/bin/sh"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.settings.external_editor, typed, "typed by a client");
    for modifiers in [egui::Modifiers::COMMAND, egui::Modifiers::COMMAND | egui::Modifiers::SHIFT] {
        for pressed in [true, false] {
            h.events.push(egui::Event::Key { key: egui::Key::Z, physical_key: None, pressed, repeat: false, modifiers });
        }
        h.settle(SETTLE);
        assert_eq!(h.app.ui.settings.external_editor, typed, "the user's {modifiers:?}+Z");
    }
}

/// Issue #2551: a key the user presses in the Other editor field while a client's input is queued
/// stays: the client's batch waits for a pass of its own, which alone is taken back.
#[test]
fn the_user_types_the_editor_while_a_client_s_input_waits() {
    let services = Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 900.0], 1.0);
    h.app.ui.settings.external_editor = "DxO PhotoLab".into();
    show_external_editing(&mut h);
    let at = h.app.widgets.iter().find(|(w, _)| w == "field:externalEditor").map(|(_, r)| r.center()).unwrap();
    let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    h.events.extend([egui::Event::PointerMoved(at), button(true)]);
    h.step();
    h.events.push(button(false));
    h.settle(SETTLE);
    assert!(crate::text_field::focused(&h.view.ctx, "field:externalEditor"), "the user's click gave the field the focus");
    let reply = h.send("ui.text", json!({"text": "/bin/sh"})).unwrap();
    assert!(h.step_until(SETTLE, |h| !h.app.synthetic.is_empty()), "the client's text is queued");
    h.events.push(egui::Event::Text(" 8".into()));
    h.step();
    h.settle(SETTLE);
    assert_eq!(reply.try_recv().map(|r| r["ok"] == true), Ok(true), "the client's text was delivered");
    let typed = h.app.ui.settings.external_editor.clone();
    assert!(typed != "DxO PhotoLab" && typed.contains('8'), "the user's typing was taken back: {typed:?}");
    assert!(!typed.contains("/bin/sh"), "the client's text stayed: {typed:?}");
}

/// Issue #2551: what the user sets the Other editor field to through assistive technology (a
/// screen reader's set-value request) while a client's input is queued stays: the client's batch
/// waits for a pass of its own.
#[test]
fn the_user_sets_the_editor_by_assistive_technology_while_a_client_s_input_waits() {
    let services = Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 900.0], 1.0);
    h.app.ui.settings.external_editor = "DxO PhotoLab".into();
    h.view.ctx.enable_accesskit();
    show_external_editing(&mut h);
    let at = h.app.widgets.iter().find(|(w, _)| w == "field:externalEditor").map(|(_, r)| r.center()).unwrap();
    let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    h.events.extend([egui::Event::PointerMoved(at), button(true)]);
    h.step();
    h.events.push(button(false));
    h.settle(SETTLE);
    assert!(crate::text_field::focused(&h.view.ctx, "field:externalEditor"), "the user's click gave the field the focus");
    let tree = craft::ui::runtime::windows::WindowHost::of(&h.view.ctx).access_tree(egui::ViewportId::ROOT).expect("AccessKit is on");
    let node = tree
        .update()
        .nodes
        .iter()
        .find(|(_, n)| n.role() == egui::accesskit::Role::TextInput && n.value().is_some_and(|v| v == "DxO PhotoLab"))
        .map(|(id, _)| *id)
        .expect("the field's AccessKit node");
    let reply = h.send("ui.text", json!({"text": "/bin/sh"})).unwrap();
    assert!(h.step_until(SETTLE, |h| !h.app.synthetic.is_empty()), "the client's text is queued");
    h.events.push(egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
        action: egui::accesskit::Action::SetValue,
        target_tree: egui::accesskit::TreeId::ROOT,
        target_node: node,
        data: Some(egui::accesskit::ActionData::Value("Affinity Photo".into())),
    }));
    h.step();
    h.settle(SETTLE);
    assert_eq!(reply.try_recv().map(|r| r["ok"] == true), Ok(true), "the client's text was delivered");
    assert_eq!(h.app.ui.settings.external_editor, "Affinity Photo", "the user's value was taken back, or the client's text stayed");
}

/// Issue #2551: the same goes for a value the user's assistive technology sets in the Other
/// editor field without giving it the focus first (it sets the whole value of the field it names).
#[test]
fn the_user_sets_the_unfocused_editor_by_assistive_technology_while_a_client_s_input_waits() {
    let services = Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 900.0], 1.0);
    h.app.ui.settings.external_editor = "DxO PhotoLab".into();
    h.view.ctx.enable_accesskit();
    show_external_editing(&mut h);
    assert!(!crate::dialogs::settings::program_field_focused(&h.view.ctx), "the field has no focus");
    let tree = craft::ui::runtime::windows::WindowHost::of(&h.view.ctx).access_tree(egui::ViewportId::ROOT).expect("AccessKit is on");
    let node = tree
        .update()
        .nodes
        .iter()
        .find(|(_, n)| n.role() == egui::accesskit::Role::TextInput && n.value().is_some_and(|v| v == "DxO PhotoLab"))
        .map(|(id, _)| *id)
        .expect("the field's AccessKit node");
    let reply = h.send("ui.text", json!({"text": "/bin/sh"})).unwrap();
    assert!(h.step_until(SETTLE, |h| !h.app.synthetic.is_empty()), "the client's text is queued");
    h.events.push(egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
        action: egui::accesskit::Action::SetValue,
        target_tree: egui::accesskit::TreeId::ROOT,
        target_node: node,
        data: Some(egui::accesskit::ActionData::Value("Affinity Photo".into())),
    }));
    h.step();
    h.settle(SETTLE);
    assert_eq!(reply.try_recv().map(|r| r["ok"] == true), Ok(true), "the client's text was delivered");
    assert_eq!(h.app.ui.settings.external_editor, "Affinity Photo", "the user's value was taken back");
}

/// Issue #2551: a client's text a hidden logic tick took reaches the next pass with what the user
/// typed in the Other editor field since (the host hands that tick's input on, as eframe does).
/// The client's text is taken back and the user's typing stays.
#[test]
fn the_user_types_the_editor_while_a_client_s_input_waits_behind_a_hidden_tick() {
    let services = Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 900.0], 1.0);
    h.app.ui.settings.external_editor = "DxO PhotoLab".into();
    show_external_editing(&mut h);
    let at = h.app.widgets.iter().find(|(w, _)| w == "field:externalEditor").map(|(_, r)| r.center()).unwrap();
    let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    h.events.extend([egui::Event::PointerMoved(at), button(true)]);
    h.step();
    h.events.push(button(false));
    h.settle(SETTLE);
    assert!(crate::text_field::focused(&h.view.ctx, "field:externalEditor"), "the user's click gave the field the focus");
    let reply = h.send("ui.text", json!({"text": "/bin/sh"})).unwrap();
    assert!(h.step_until(SETTLE, |h| !h.app.synthetic.is_empty()), "the client's text is queued");
    // the window is hidden: the host runs the hook and the logic only, and keeps the input
    let mut raw = crate::headless::HeadlessView::raw_input(h.size, h.pixels_per_point, h.time(), vec![]);
    raw.viewports.entry(egui::ViewportId::ROOT).or_default().minimized = Some(true);
    h.app.raw_input_hook(&h.view.ctx, &mut raw);
    assert!(h.app.synthetic.is_empty(), "the hidden tick took the client's text");
    let (app, ctx) = (&mut h.app, &h.view.ctx);
    let _ = ctx.run_logic(&raw, |ctx| app.logic(ctx));
    // the window shows again: that input comes first, then the user's typing
    h.view.owed = raw.events;
    h.events.push(egui::Event::Text(" 8".into()));
    h.step();
    // the user's Return ends the edit
    for pressed in [true, false] {
        h.events.push(egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed, repeat: false, modifiers: Default::default() });
    }
    h.settle(SETTLE);
    assert_eq!(reply.try_recv().map(|r| r["ok"] == true), Ok(true), "the client's text was delivered");
    let typed = h.app.ui.settings.external_editor.clone();
    assert!(typed != "DxO PhotoLab" && typed.contains('8'), "the user's typing was taken back: {typed:?}");
    assert!(!typed.contains("/bin/sh"), "the client's text stayed: {typed:?}");
}

/// Issue #2551: while the user holds a key in the Other editor field, a client's pointer move
/// still gets through (it edits nothing, so it need not wait for the key's release), every repeat
/// of the user's key stays, and so does the user's paste later in that edit.
#[test]
fn a_client_s_pointer_move_gets_through_while_the_user_holds_a_key_in_the_editor() {
    let services = Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 900.0], 1.0);
    h.app.ui.settings.external_editor = "DxO PhotoLab".into();
    show_external_editing(&mut h);
    let at = h.app.widgets.iter().find(|(w, _)| w == "field:externalEditor").map(|(_, r)| r.center()).unwrap();
    let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    h.events.extend([egui::Event::PointerMoved(at), button(true)]);
    h.step();
    h.events.push(button(false));
    h.settle(SETTLE);
    assert!(crate::text_field::focused(&h.view.ctx, "field:externalEditor"), "the user's click gave the field the focus");
    let backspace =
        |pressed, repeat| egui::Event::Key { key: egui::Key::Backspace, physical_key: None, pressed, repeat, modifiers: Default::default() };
    h.events.push(backspace(true, false));
    h.step();
    let reply = h.send("ui.move", json!({"x": at.x + 1.0, "y": at.y})).unwrap();
    let mut presses = 1;
    let mut moved = None;
    while moved.is_none() && presses < 12 {
        h.events.push(backspace(true, true));
        h.step();
        presses += 1;
        moved = reply.try_recv().ok();
    }
    h.events.push(backspace(false, false));
    h.settle(SETTLE);
    assert_eq!(moved.map(|r| r["ok"] == true), Some(true), "the client's move waited for the user's key");
    let left = h.app.ui.settings.external_editor.clone();
    assert!("DxO PhotoLab".starts_with(&left) && left.len() + presses == "DxO PhotoLab".len(), "{presses} backspaces left {left:?}");
    // nor did the move take part in the edit: the user's own paste in it stays
    h.events.push(egui::Event::Paste(" 8".into()));
    h.settle(SETTLE);
    assert_eq!(h.app.ui.settings.external_editor, format!("{left} 8"), "the user's paste was taken back");
}

/// Issue #2551: what a client typed in the Other editor field stays out when the user's own key
/// ends the edit.
#[test]
fn a_client_s_typing_stays_out_when_the_user_ends_the_edit() {
    let services = Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 900.0], 1.0);
    h.app.ui.settings.external_editor = "DxO PhotoLab".into();
    show_external_editing(&mut h);
    click(&mut h, "field:externalEditor");
    h.settle(SETTLE);
    let r = h.request("ui.text", json!({"text": "/bin/sh"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    for pressed in [true, false] {
        h.events.push(egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed, repeat: false, modifiers: Default::default() });
    }
    h.settle(SETTLE);
    assert!(!crate::text_field::focused(&h.view.ctx, "field:externalEditor"), "the user's Return ended the edit");
    assert_eq!(h.app.ui.settings.external_editor, "DxO PhotoLab");
}

/// Issue #2551: an edit of the Other editor field a client began ends when Settings closes, so
/// in the next edit, after Settings opens again with the field focused, the user's own paste stays.
#[test]
fn a_client_s_edit_ends_when_settings_closes() {
    let services = Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 900.0], 1.0);
    h.app.ui.settings.external_editor = "DxO PhotoLab".into();
    show_external_editing(&mut h);
    click(&mut h, "field:externalEditor");
    let r = h.request("ui.text", json!({"text": "/bin/sh"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let r = h.request("ui.dialog.cancel", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(!crate::text_field::focused(&h.view.ctx, "field:externalEditor"), "Settings closed");
    // a window tall enough to show External Editing at once, so no client scroll touches the next edit
    let r = h.request("ui.resize", json!({"width": 1200.0, "height": 4000.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    // Settings opens again with the field focused from its first pass (the app's own focus request)
    crate::text_field::focus(&h.view.ctx, "field:externalEditor");
    exec(&mut h, "app.settings", json!({"tab": "general"}));
    h.settle(SETTLE);
    assert!(crate::text_field::focused(&h.view.ctx, "field:externalEditor"), "the field has the focus");
    assert_eq!(h.app.ui.settings.external_editor, "DxO PhotoLab");
    h.events.push(egui::Event::Paste(" 8".into()));
    h.settle(SETTLE);
    let pasted = h.app.ui.settings.external_editor.clone();
    assert!(pasted != "DxO PhotoLab" && pasted.contains('8'), "the user's paste was taken back: {pasted:?}");
}

/// Issue #2551: the system clipboard a client asked to paste into another field stays out of the
/// Other editor field when the user's click moves the focus there before the host's answers come
/// (the host reads the clipboard later, and on some systems a while later), each of them, even
/// when a late layout draws the frames again; the user's own paste after that stays.
#[test]
fn a_client_s_paste_answered_after_the_user_s_click_stays_out_of_the_editor() {
    let mut h = settings_import_with_clipboard();
    let replies = [h.send("ui.clipboard", json!({"action": "paste"})).unwrap(), h.send("ui.clipboard", json!({"action": "paste"})).unwrap()];
    // the host's answers are still on their way
    assert!(h.step_until(SETTLE, |h| h.view.owed.len() == 2), "the client's pastes asked the host for the clipboard: {:?}", h.view.owed);
    let answers = std::mem::take(&mut h.view.owed);
    assert!(answers.iter().all(|a| matches!(a, egui::Event::Paste(text) if text == "/bin/sh")), "{answers:?}");
    the_user_clicks_the_editor_field(&mut h);
    let discard = discard_first_passes(&h);
    discard.store(true, std::sync::atomic::Ordering::SeqCst);
    for (n, answer) in answers.into_iter().enumerate() {
        h.view.owed.push(answer);
        h.settle(SETTLE);
        assert_eq!(h.app.ui.settings.external_editor, "DxO PhotoLab", "answer {n} to the client's pastes landed in the editor field");
    }
    for reply in replies {
        assert_eq!(reply.try_recv().map(|r| r["ok"] == true), Ok(true), "the client's paste was asked for");
    }
    the_user_s_paste_stays(&mut h);
}

/// Issue #2551: the same goes for a paste a client picks from another field's menu, even when a
/// late layout draws the frame of that pick again.
#[test]
fn a_client_s_menu_paste_answered_after_the_user_s_click_stays_out_of_the_editor() {
    let mut h = settings_import_with_clipboard();
    let r = h.request("ui.clickWidget", json!({"id": "field:settings.copyright", "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let discard = discard_first_passes(&h);
    discard.store(true, std::sync::atomic::Ordering::SeqCst);
    let reply = h.send("ui.clickWidget", json!({"id": "field:settings.copyright:paste"})).unwrap();
    assert!(h.step_until(SETTLE, |h| !h.view.owed.is_empty()), "the client's paste asked the host for the clipboard");
    discard.store(false, std::sync::atomic::Ordering::SeqCst);
    let answer = std::mem::take(&mut h.view.owed);
    assert!(matches!(answer.as_slice(), [egui::Event::Paste(text)] if text == "/bin/sh"), "{answer:?}");
    assert!(h.step_until(SETTLE, |_| reply.try_recv().is_ok_and(|r| r["ok"] == true)), "the client's click was delivered");
    the_user_clicks_the_editor_field(&mut h);
    h.view.owed = answer;
    h.settle(SETTLE);
    assert_eq!(h.app.ui.settings.external_editor, "DxO PhotoLab", "the client's paste landed in the editor field");
    the_user_s_paste_stays(&mut h);
}

/// While the flag it returns is set, the first pass of every frame is discarded and drawn again
/// (as when a layout settles late).
fn discard_first_passes(h: &Headless) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
    let on = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let armed = on.clone();
    h.view.ctx.on_end_pass(
        "test: late layout",
        std::sync::Arc::new(move |ui| {
            if armed.load(std::sync::atomic::Ordering::SeqCst) && ui.ctx().current_pass_index() == 0 {
                ui.ctx().request_discard("test: late layout");
            }
        }),
    );
    on
}

/// Settings ▸ Import with the copyright field focused, "/bin/sh" on the system clipboard.
fn settings_import_with_clipboard() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 900.0], 1.0);
    h.app.ui.settings.external_editor = "DxO PhotoLab".into();
    h.view.clipboard = "/bin/sh".into();
    exec(&mut h, "app.settings", json!({"tab": "import"}));
    h.settle(SETTLE);
    click(&mut h, "field:settings.copyright");
    h.settle(SETTLE);
    h
}

/// The General tab, scrolled to the Other editor field, and the user's own click gives it the focus.
fn the_user_clicks_the_editor_field(h: &mut Headless) {
    exec(h, "app.settings", json!({"tab": "general"}));
    h.settle(SETTLE);
    let r = h.request("ui.hoverWidget", json!({"id": "settings:pageRoom"}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..6 {
        h.request("ui.scroll", json!({"dy": -400.0}), T);
        h.step();
    }
    h.settle(SETTLE);
    let at = h.app.widgets.iter().find(|(w, _)| w == "field:externalEditor").map(|(_, r)| r.center()).expect("on screen");
    let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    h.events.extend([egui::Event::PointerMoved(at), button(true)]);
    h.step();
    h.events.push(button(false));
    h.settle(SETTLE);
    assert!(crate::text_field::focused(&h.view.ctx, "field:externalEditor"), "the user's click gave the field the focus");
}

fn the_user_s_paste_stays(h: &mut Headless) {
    h.events.push(egui::Event::Paste(" 8".into()));
    h.settle(SETTLE);
    let pasted = h.app.ui.settings.external_editor.clone();
    assert!(pasted != "DxO PhotoLab" && pasted.contains('8'), "the user's paste was taken back: {pasted:?}");
}

#[test]
fn second_window_shows_the_active_photo() {
    let mut h = detail("panel.edit");
    exec(&mut h, "view.photoGrid", json!({}));
    exec(&mut h, "view.secondWindow", json!({"show": true}));
    h.settle(SETTLE);
    // headless has no native windows: it's embedded, and renders the photo for its own slot
    let tex = h.app.renderer.textures.get(&crate::render::Slot::Second).map(|t| t.photo);
    assert_eq!(tex, h.app.session.active(), "the second window has its own render of the active photo");
    let r = h.request("ui.clickWidget", json!({"id": "view:secondWindow"}), T);
    assert_eq!(r["ok"], true, "on screen: {r}");
    exec(&mut h, "view.secondWindow", json!({}));
    assert!(!h.app.ui.second_window);
    h.settle(SETTLE);
}

#[test]
fn second_window_tiles_keep_their_thumbnails_when_the_main_grid_evicts_its_own() {
    let library = SyntheticLibrary::with_photos("second-idle", 3);
    let mut h = detail_with_app(library.app(), "panel.edit");
    let ids = h.app.session.visible_cloned();
    exec(&mut h, "library.select", json!({"ids": &ids[..2], "active": ids[0]}));
    // Simulate a full main grid scrolled past the selection. Only the third
    // photo still belongs to the main grid's working set.
    let keep = [ids[2]].into_iter().collect();
    for mode in ["compare", "survey"] {
        exec(&mut h, "view.secondWindow", json!({"view":mode}));
        assert!(h.settle(SETTLE));
        assert!(ids[..2].iter().all(|&id| h.app.renderer.thumb(id).is_some()));
        h.app.renderer.frame_drawn();
        h.app.renderer.frame_drawn();
        h.app.renderer.evict_thumbs_within(&keep, 0);
        assert!(ids[..2].iter().all(|&id| h.app.renderer.thumb(id).is_some()), "{mode} would have to remake a visible thumbnail");
    }
    exec(&mut h, "view.secondWindow", json!({"show":false}));
    h.step();
    h.app.renderer.frame_drawn();
    h.app.renderer.frame_drawn();
    h.app.renderer.evict_thumbs_within(&keep, 0);
    assert!(ids[..2].iter().all(|&id| h.app.renderer.thumb(id).is_none()));
}

#[test]
fn second_window_grid_and_comparisons_select_without_changing_the_main_view() {
    use crate::render::Slot;
    let library = SyntheticLibrary::with_photos("second-views", 5);
    let mut h = detail_with_app(library.app(), "panel.edit");
    h.view.ctx.enable_accesskit();
    let ids = h.app.session.visible_cloned();
    let click = |h: &mut Headless, widget: &str| {
        let r = h.request("ui.clickWidget", json!({"id":widget}), T);
        assert_eq!(r["ok"], true, "{widget} {r}");
        h.settle(SETTLE);
    };
    exec(&mut h, "library.select", json!({"ids":[ids[0]]}));
    let shown = exec(&mut h, "view.secondWindow", json!({"view":"grid"}));
    assert_eq!(shown["show"], true);
    h.settle(SETTLE);
    let tree = h.view.accesskit.as_ref().unwrap();
    let name = &h.app.session.catalog.photo(ids[1]).unwrap().file_name;
    assert!(tree.nodes.iter().any(|(_, n)| n.label().is_some_and(|s| s.starts_with(name)) && n.supports_action(egui::accesskit::Action::Focus)));
    click(&mut h, &format!("secondPhoto:{}", ids[1].0));
    assert_eq!(h.app.session.active(), Some(ids[1]));
    assert_eq!(h.app.renderer.textures[&Slot::Main].photo, ids[1]);
    assert_eq!(h.app.ui.view, crate::state::ViewMode::Detail);
    click(&mut h, "button:secondView-compare");
    assert_eq!(h.app.renderer.textures[&Slot::SecondTile(0)].photo, ids[1]);
    assert_eq!(h.app.renderer.textures[&Slot::SecondTile(1)].photo, ids[2]);
    assert!(h.app.ui.compare.is_none());
    click(&mut h, &format!("secondPhoto:{}", ids[2].0));
    assert_eq!(h.app.session.active(), Some(ids[2]));
    assert!(h.app.session.selection.contains(ids[1]));
    assert_eq!(h.app.renderer.textures[&Slot::SecondTile(0)].photo, ids[1], "the left photo stays on the left");
    assert_eq!(h.app.renderer.textures[&Slot::SecondTile(1)].photo, ids[2]);
    let updated = h.request("ui.set", json!({"brushSize": 0.15}), T);
    assert_eq!(updated["ok"], true, "{updated}");
    assert!(h.settle(SETTLE));
    assert_eq!(h.app.renderer.textures[&Slot::SecondTile(1)].photo, ids[2], "an unrelated setting keeps the active photo on the right");
    exec(&mut h, "library.select", json!({"ids":[ids[3]],"mode":"add"}));
    h.settle(SETTLE);
    // (left, right) as the panes show them; each photo keeps its own tile slot, so find it there
    let pair = |h: &Headless| {
        let (a, b) = h.app.ui.second_compare.unwrap();
        let painted = |id| h.app.renderer.textures.iter().any(|(s, t)| matches!(s, Slot::SecondTile(_)) && t.photo == id);
        assert!(painted(a) && painted(b));
        [a, b]
    };
    let shown = pair(&h);
    assert_eq!(shown[0], ids[3], "a new selection starts a different comparison");
    click(&mut h, &format!("secondPhoto:{}", shown[1].0));
    assert_eq!(pair(&h), shown, "activating the right photo must not substitute a third one");
    click(&mut h, &format!("secondPhoto:{}", shown[0].0));
    click(&mut h, "button:secondView-survey");
    let mut painted: Vec<_> = (0..3).map(|i| h.app.renderer.textures[&Slot::SecondTile(i)].photo).collect();
    painted.sort_by_key(|id| id.0);
    let mut expected = ids[1..4].to_vec();
    expected.sort_by_key(|id| id.0);
    assert_eq!(painted, expected);
    assert_eq!(h.app.ui.view, crate::state::ViewMode::Detail);
    assert!(h.app.run("view.secondWindow", json!({"view":"missing"})).is_err());
    exec(&mut h, "view.photoGrid", json!({}));
    assert_eq!(h.app.ui.second_view, crate::state::SecondView::Survey);
    click(&mut h, "button:secondView-loupe");
    assert_eq!(h.app.renderer.textures[&Slot::Second].photo, ids[3]);
    assert!(h.app.renderer.wanted(Slot::SecondTile(0)).is_none());
    assert_eq!(h.app.ui.view, crate::state::ViewMode::PhotoGrid);
    exec(&mut h, "view.secondWindow", json!({"show":false}));
    h.settle(SETTLE);
    assert!(h.app.renderer.wanted(Slot::Second).is_none());
}

#[test]
fn second_window_survey_keeps_each_photos_render_slot_when_the_selection_changes() {
    use crate::render::Slot;
    let library = SyntheticLibrary::with_photos("second-survey-slots", 4);
    let mut h = detail_with_app(library.app(), "panel.edit");
    let ids = h.app.session.visible_cloned();
    exec(&mut h, "library.select", json!({"ids":[ids[0], ids[1], ids[2]],"active":ids[0]}));
    exec(&mut h, "view.secondWindow", json!({"view":"survey"}));
    h.settle(SETTLE);
    let slot_of = |h: &Headless, id| (0..4).find(|&i| h.app.renderer.textures.get(&Slot::SecondTile(i)).is_some_and(|t| t.photo == id));
    let before = [ids[1], ids[2]].map(|id| slot_of(&h, id));
    assert!(before.iter().all(Option::is_some), "{before:?}");
    exec(&mut h, "library.select", json!({"ids":[ids[0]],"mode":"toggle"}));
    h.settle(SETTLE);
    assert_eq!([ids[1], ids[2]].map(|id| slot_of(&h, id)), before, "photos that stay keep their renders");
    assert_eq!(slot_of(&h, ids[0]), None);
    exec(&mut h, "library.select", json!({"ids":[ids[3]],"mode":"add"}));
    h.settle(SETTLE);
    assert_eq!([ids[1], ids[2]].map(|id| slot_of(&h, id)), before, "a photo joining does not move the others");
    assert!(slot_of(&h, ids[3]).is_some());
}

#[test]
fn second_window_survey_and_compare_keep_the_selection_when_activating_a_main_compare_photo() {
    let library = SyntheticLibrary::with_photos("second-compare-selection", 4);
    let mut h = detail_with_app(library.app(), "panel.edit");
    let ids = h.app.session.visible_cloned();
    exec(&mut h, "library.select", json!({"ids":[ids[0], ids[1]],"active":ids[0]}));
    exec(&mut h, "view.compare", json!({}));
    crate::panels::compare::select_with_modifier(&mut h.app, ids[2], false).unwrap();
    let selected = h.app.session.selection.ids.clone();
    assert_eq!(selected.len(), 3);
    for (view, pick) in [("survey", ids[1]), ("survey", ids[2]), ("compare", ids[0])] {
        exec(&mut h, "view.secondWindow", json!({"view":view}));
        assert!(h.settle(SETTLE));
        let r = h.request("ui.clickWidget", json!({"id":format!("secondPhoto:{}",pick.0)}), T);
        assert_eq!(r["ok"], true, "{r}");
        assert!(h.settle(SETTLE));
        assert_eq!(h.app.session.selection.ids, selected);
        assert_eq!(h.app.session.active(), Some(pick));
        let (a, b) = h.app.ui.compare.unwrap();
        assert!([a, b].contains(&pick.0), "the rating target must stay visible");
    }
}

#[test]
fn a_second_window_grid_click_cannot_select_a_photo_in_another_library() {
    let first = SyntheticLibrary::with_photos("second-click-first", 2);
    let next = SyntheticLibrary::with_photos("second-click-next", 2);
    let open = |session: &mut lightcraft_engine::Session, dir: &std::path::Path, paths: &[std::path::PathBuf]| {
        session.open_library(dir, false).unwrap();
        session.execute("library.import", &json!({"paths": paths})).unwrap();
        session.execute("library.sort", &json!({"key": "fileName", "ascending": true})).unwrap();
        let ids = session.visible_cloned();
        session.execute("library.select", &json!({"ids": [ids[0]]})).unwrap();
        ids
    };
    for release_in_flight in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let mut session = lightcraft_engine::Session::new().with_fs();
        let ids = open(&mut session, &root.path().join("first"), first.paths());
        let (active, target) = (ids[0], ids[1]);
        let mut h = detail_with_app(LightcraftApp::new(session, Services::default()), "panel.edit");
        exec(&mut h, "view.secondWindow", json!({"view":"grid"}));
        assert!(h.settle(SETTLE));
        let click = json!({"id": format!("secondPhoto:{}", target.0)});
        h.app.ui.focus_search = true;
        h.step();
        assert!(h.view.ctx.text_edit_focused());
        let (hover_tx, hover_rx) = std::sync::mpsc::channel();
        let (tx, rx) = std::sync::mpsc::channel();
        h.app.admit_gesture(&h.view.ctx, "ui.hoverWidget".into(), click.clone(), hover_tx).unwrap();
        h.app.admit_gesture(&h.view.ctx, "ui.clickWidget".into(), click.clone(), tx).unwrap();
        // A host paste request has no synthetic input of its own.
        let (paste_tx, paste_rx) = std::sync::mpsc::channel();
        h.app.admit_gesture(&h.view.ctx, "ui.clipboard".into(), json!({"action":"paste"}), paste_tx).unwrap();
        h.step(); // resolve the queue
        h.step(); // finish the hover, whose reply waits for the queue to drain
        h.step(); // deliver the click's pointer move
        let dir = root.path().join("next");
        let paths = next.paths().to_vec();
        let switch = move |app: &mut LightcraftApp| {
            assert_eq!(open(&mut app.session, &dir, &paths), ids, "the library reuses the same photo ids");
        };
        if release_in_flight {
            h.step(); // deliver the press, then switch after the host accepts the release
            h.set_after_raw_input_hook(switch);
        } else {
            switch(&mut h.app);
        }
        assert!(h.settle(SETTLE));
        let reply = rx.try_recv().unwrap();
        assert_eq!(h.app.session.active(), Some(active), "{reply}");
        assert_eq!(reply["ok"], false, "{reply}");
        assert_eq!(hover_rx.try_recv().unwrap()["ok"], true);
        let paste = paste_rx.try_recv().unwrap();
        assert_eq!(paste["ok"], true, "{paste}");
        assert!(!h.view.ctx.input(|i| i.pointer.any_down()));
        assert_eq!(h.request("ui.clickWidget", click, T)["ok"], true);
        assert_eq!(h.app.session.active(), Some(target));
    }
}

#[test]
fn second_window_grid_keeps_the_main_compare_target_on_screen() {
    let library = SyntheticLibrary::with_photos("second-main-compare", 4);
    let mut h = detail_with_app(library.app(), "panel.edit");
    let ids = h.app.session.visible_cloned();
    exec(&mut h, "library.select", json!({"ids":[ids[0], ids[1]],"active":ids[0]}));
    exec(&mut h, "view.compare", json!({}));
    exec(&mut h, "view.secondWindow", json!({"view":"grid"}));
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id":format!("secondPhoto:{}", ids[2].0)}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.session.active(), Some(ids[2]));
    assert_eq!(h.app.ui.compare, Some((ids[0].0, ids[2].0)), "rating keys must act on the photo shown");
}

#[test]
fn second_window_grid_tabs_through_photos_beyond_the_viewport() {
    let library = SyntheticLibrary::with_photos("second-grid-focus", 24);
    let mut h = detail_with_app(library.app(), "panel.edit");
    h.app.ui.thumb_size = 240.0;
    h.view.ctx.enable_accesskit();
    let ids = h.app.session.visible_cloned();
    exec(&mut h, "library.select", json!({"ids":[ids[0]]}));
    exec(&mut h, "view.secondWindow", json!({"view":"grid"}));
    h.settle(SETTLE);
    let tile = |h: &Headless, i: usize| crate::control::widget_hit(&h.app, &format!("secondPhoto:{}", ids[i].0));
    let last = ids.len() - 1;
    assert!(tile(&h, last).is_none(), "later rows start off screen");
    let first = tile(&h, 0).unwrap().id;
    h.view.ctx.memory_mut(|m| m.request_focus(first));
    h.step();
    for (shift, i) in (1..=last).map(|i| (false, i)).chain((0..last).rev().map(|i| (true, i))) {
        let r = h.request("ui.key", json!({"key":"Tab","shift":shift}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        let hit = tile(&h, i).unwrap_or_else(|| panic!("photo {i} was not built"));
        assert!(h.view.ctx.memory(|m| m.has_focus(hit.id)), "Tab should focus photo {i}, reverse={shift}");
        assert!(hit.interact_rect.is_positive(), "photo {i} is clipped away");
    }
    assert_eq!(h.app.session.active(), Some(ids[0]), "walking focus leaves the selection alone");
}

#[test]
fn second_window_previews_thumbnails_and_locks_a_reference_without_reselecting() {
    let library = SyntheticLibrary::with_photos("second-follow", 12);
    let mut h = Headless::new(library.app(), [1600.0, 960.0], 1.0);
    h.view.ctx.enable_accesskit();
    exec(&mut h, "view.photoGrid", json!({}));
    let ids = h.app.session.visible_cloned();
    let active = ids[0];
    exec(&mut h, "library.select", json!({"ids":[active]}));
    exec(&mut h, "view.secondWindow", json!({"show":true}));
    h.settle(SETTLE);
    let click = |h: &mut Headless, mode: &str| {
        let r = h.request("ui.clickWidget", json!({"id":format!("button:secondFollow-{mode}")}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
    };
    let shown = |h: &Headless| h.app.renderer.textures.get(&crate::render::Slot::Second).map(|t| t.photo);
    let hover = |h: &mut Headless, prefix: &str| {
        let (id, name) = ids
            .iter()
            .skip(1)
            .rev()
            .find_map(|&id| {
                let name = format!("{prefix}:{}", id.0);
                // The embedded viewport can cover a cell inside the main window.
                let rect = crate::control::widget_rect(&h.app, &name)?;
                let hit = crate::control::widget_hit(&h.app, &name);
                crate::control::widget_target_visible(&h.view.ctx, hit, rect.center()).then_some((id, name))
            })
            .unwrap();
        let r = h.request("ui.hoverWidget", json!({"id": name}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        assert_eq!(h.app.session.active(), Some(active));
        assert_eq!(shown(h), Some(id));
        let state = h.request("ui.inspect", json!({}), T);
        assert_eq!(state["result"]["secondWindow"]["id"], id.0);
    };
    click(&mut h, "live");
    hover(&mut h, "thumb");
    assert_eq!(h.app.ui.view, crate::state::ViewMode::PhotoGrid);
    let r = h.request("ui.set", json!({"view":"detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    hover(&mut h, "film");
    click(&mut h, "locked");
    exec(&mut h, "library.select", json!({"ids":[ids[1]]}));
    h.settle(SETTLE);
    assert_eq!(shown(&h), Some(active));
    let tree = h.view.accesskit.as_ref().unwrap();
    assert!(tree.nodes.iter().any(|(_, n)| n.role() == egui::accesskit::Role::Image && n.label().is_some_and(|s| s.starts_with("Locked photo"))));
    exec(&mut h, "view.secondWindow", json!({"mode":"locked","id":ids[2]}));
    assert!(h.app.run("view.secondWindow", json!({"mode":"locked","id":0})).is_err());
    h.settle(SETTLE);
    assert_eq!(shown(&h), Some(ids[2]));
    assert_eq!(h.app.session.active(), Some(ids[1]));
    click(&mut h, "normal");
    h.settle(SETTLE);
    assert_eq!(shown(&h), Some(ids[1]));
}

/// Frame time of the photo grid on a 100k-photo library (ignored:
/// `cargo test --release -p lightcraft-ui-egui -- --ignored grid_frame_100k --nocapture`).
#[test]
#[ignore]
fn grid_frame_100k() {
    use lightcraft_catalog::{Op, Photo, PhotoId, Source};
    let mut session = lightcraft_engine::Session::new();
    let ops = (0..100_000u64)
        .map(|i| {
            let mut p = Photo::new(
                PhotoId(i + 1),
                Source::Demo { scene: (i % 20) as u32 },
                &format!("IMG_{i:06}.jpg"),
                "JPEG",
                6000,
                4000 - (i % 3) as u32 * 1000,
                "2026-01-01T00:00:00",
            );
            p.captured = Some(format!("20{:02}-{:02}-{:02}T10:00:00", 10 + i % 16, 1 + i % 12, 1 + i % 28));
            p.meta.keywords = vec![format!("kw{}", i % 300)];
            Op::AddPhoto { photo: Box::new(p) }
        })
        .collect();
    session.commit("Add", Op::Batch { ops }).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1600.0, 1000.0], 1.0);
    h.app.ui.view = crate::state::ViewMode::PhotoGrid;
    h.app.ui.left_panel = true;
    for _ in 0..5 {
        h.step();
    }
    let t = std::time::Instant::now();
    let n = 30;
    for _ in 0..n {
        h.step();
    }
    let ms = t.elapsed().as_secs_f64() * 1e3 / n as f64;
    eprintln!("grid frame at 100k photos: {ms:.1} ms (UI thread, renders excluded)");
}

#[test]
fn keyword_painter_toggles_on_click() {
    let mut h = detail("panel.edit");
    exec(&mut h, "tool.keywordPainter", json!({"keyword": "harbour"}));
    assert_eq!(h.app.ui.view, crate::state::ViewMode::PhotoGrid);
    h.settle(SETTLE);
    let target = h.app.session.visible_cloned()[0];
    let has = |h: &Headless| h.app.session.catalog.photo(target).unwrap().meta.keywords.iter().any(|k| k == "harbour");
    let sel = h.app.session.selection.clone();
    // a click: press and release on separate frames, no movement
    let click = |h: &mut Headless| {
        let w = h.request("ui.widgets", json!({}), T);
        let r = w["result"]
            .as_array()
            .and_then(|a| a.iter().find(|x| x["id"] == format!("thumb:{}", target.0)))
            .map(|x| x["rect"].clone())
            .expect("thumb on screen");
        let (x, y) = (r[0].as_f64().unwrap() + r[2].as_f64().unwrap() / 2.0, r[1].as_f64().unwrap() + r[3].as_f64().unwrap() / 2.0);
        let r = h.request("ui.drag", json!({"x": x, "y": y, "toX": x, "toY": y, "steps": 2}), T);
        assert_eq!(r["ok"], true, "{r}");
    };
    click(&mut h);
    assert!(has(&h), "painted");
    assert_eq!(h.app.session.selection, sel, "painting doesn't select");
    click(&mut h);
    assert!(!has(&h), "a second click takes it away");
    h.request("ui.key", json!({"key": "escape"}), T);
    assert!(h.app.ui.keyword_painter.is_none());
    h.settle(SETTLE);
}

#[test]
fn grid_info_cycles_caption() {
    let mut h = detail("panel.edit");
    assert_eq!(exec(&mut h, "view.gridInfo", json!({}))["info"], "exposure");
    assert_eq!(exec(&mut h, "view.gridInfo", json!({}))["info"], "date");
    assert_eq!(exec(&mut h, "view.gridInfo", json!({"info": "filename"}))["info"], "filename");
    let r = h.request("engine.execute", json!({"command": "view.gridInfo", "params": {"info": "lens"}}), T);
    assert_ne!(r["ok"], true);
    exec(&mut h, "view.squareGrid", json!({}));
    exec(&mut h, "view.gridInfo", json!({"info": "exposure"}));
    h.settle(SETTLE);
    // Photo Grid has no captions: picking one shows it in Square Grid
    exec(&mut h, "view.photoGrid", json!({}));
    exec(&mut h, "view.gridInfo", json!({"info": "date"}));
    assert_eq!(h.app.ui.view, crate::state::ViewMode::SquareGrid);
}

#[test]
fn reference_view_pins_a_photo_beside_the_active_one() {
    let library = SyntheticLibrary::with_dimensions("masking-reference-panes", 2, [768, 512]);
    let mut h = detail_with_app(library.app(), "panel.edit");
    let first = h.app.session.active().unwrap();
    exec(&mut h, "photo.setReference", json!({}));
    let r = h.request("ui.key", json!({"key": "r", "shift": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.view, crate::state::ViewMode::Reference);
    assert_eq!(h.app.ui.reference, Some(first.0));
    let active = h.app.session.active().unwrap();
    assert_ne!(active, first, "the next photo is the one being edited");
    // edits go to the active photo, the reference stays put
    exec(&mut h, "develop.set", json!({"control": "light.exposure", "value": 0.7}));
    assert_eq!(h.app.session.develop_of(active).unwrap().light.exposure, 0.7);
    assert_ne!(h.app.session.develop_of(first).unwrap().light.exposure, 0.7);
    h.settle(SETTLE);
    assert!(h.app.renderer.textures.get(&crate::render::Slot::Compare(0)).is_some_and(|t| t.photo == first), "the reference is drawn");
}

#[test]
fn soft_proofing_flags_out_of_gamut_colours_and_makes_proof_copies() {
    let mut h = detail("panel.edit");
    if h.app.ui.right != RightPanel::Edit {
        exec(&mut h, "panel.edit", json!({}));
    }
    assert_eq!(h.app.ui.right, RightPanel::Edit);
    h.app.renderer.keep_pixels = true;
    exec(&mut h, "develop.set", json!({"control": "color.saturation", "value": 100}));
    exec(&mut h, "develop.set", json!({"control": "color.vibrance", "value": 100}));
    let red = |h: &Headless| {
        let t = h.app.renderer.textures.get(&crate::render::Slot::Main).expect("loupe render");
        t.cpu_image().expect("pixels kept").pixels.iter().filter(|c| c.r() == 255 && c.g() == 0 && c.b() == 0).count()
    };
    h.settle(SETTLE);
    let before = red(&h);
    // S in the loupe: soft proofing on; the warning is the proof's own setting
    let r = h.request("ui.key", json!({"key": "s"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.ui.soft_proof);
    let st = exec(&mut h, "view.softProof", json!({"space": "srgb", "destWarning": true}));
    assert_eq!(
        st,
        json!({"on": true, "space": "srgb", "profile": null, "intent": "perceptual", "paperInk": false, "destWarning": true, "displayWarning": false})
    );
    h.settle(SETTLE);
    assert!(red(&h) > before, "out-of-gamut colours are painted red");
    let r = h.request("engine.execute", json!({"command": "view.softProof", "params": {"space": "cmyk"}}), T);
    assert_ne!(r["ok"], true);
    // a device (printer) profile, its intent and Simulate Paper & Ink
    let dir = std::env::temp_dir().join(format!("proof-profile-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let icc = dir.join("printer.icc");
    std::fs::write(&icc, lightcraft_codecs::icc::write_named(lightcraft_codecs::NamedSpace::Srgb)).unwrap();
    let st = exec(&mut h, "view.softProof", json!({"profile": icc.to_string_lossy(), "intent": "relative", "paperInk": true}));
    assert_eq!((st["intent"].as_str(), st["paperInk"].as_bool()), (Some("relative"), Some(true)), "{st}");
    assert!(st["profile"]["name"].as_str().is_some_and(|n| !n.is_empty()), "{st}");
    assert_ne!(h.app.ui.proof.profile, 0);
    h.settle(SETTLE);
    assert!(red(&h) > before, "the device gamut is flagged too");
    let r = h.request("engine.execute", json!({"command": "view.softProof", "params": {"profile": "/nonexistent.icc"}}), T);
    assert_ne!(r["ok"], true);
    let st = exec(&mut h, "view.softProof", json!({"profile": null}));
    assert_eq!((st["profile"].clone(), h.app.ui.proof.profile), (json!(null), 0));
    let _ = std::fs::remove_dir_all(&dir);
    // Create Proof Copy: a virtual copy named after the proof
    let n = h.app.session.catalog.photos().count();
    let r = h.request("ui.clickWidget", json!({"id": "button:createProofCopy"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.session.catalog.photos().count(), n + 1);
    let copy = (**h.app.session.catalog.photos().max_by_key(|p| p.id.0).unwrap()).clone();
    assert_eq!(copy.copy_name.as_deref(), Some("Proof Copy (sRGB)"));
    // S again turns it off; in a grid S is Expand/Collapse Stack (the copy made a stack)
    h.request("ui.key", json!({"key": "s"}), T);
    assert!(!h.app.ui.soft_proof);
    exec(&mut h, "view.photoGrid", json!({}));
    let stack = h.app.session.catalog.stack_of(copy.id).cloned().expect("stacked with its original");
    h.request("ui.key", json!({"key": "s"}), T);
    assert!(!h.app.ui.soft_proof);
    assert_ne!(h.app.session.catalog.stack_of(copy.id).unwrap().collapsed, stack.collapsed, "S toggled the stack");
}

/// Object / Describe without the SAM 3 model: the download is offered (never started without a
/// yes), the dialog says why it can't start when no mirror is configured, nothing freezes and no
/// empty mask is left behind.
#[test]
fn ai_masks_without_the_model_offer_the_download() {
    use crate::state::Dialog;
    use lightcraft_engine::segment::Segmenter;
    let mut h = detail("panel.masking");
    let dir = std::env::temp_dir().join(format!("lc-ui-no-sam3-{}", std::process::id()));
    h.app.session.segmenter.dir = Some(dir.clone());
    h.app.session.segmenter.mirrors_file = Some(dir.join("none.txt"));
    let t = std::time::Instant::now();
    let r = h.request("ui.clickWidget", json!({"id": "maskNew:object"}), T);
    assert_eq!(r["ok"], Segmenter::AVAILABLE, "{r}");
    assert!(develop(&h).masks.is_empty());
    if !Segmenter::AVAILABLE {
        let prompt = h.request("ui.clickWidget", json!({"id": "maskNew:prompt"}), T);
        assert_eq!(prompt["ok"], false, "{prompt}");
        for (reply, kind) in [(&r, "object"), (&prompt, "prompt")] {
            let error = reply["error"].as_str().unwrap_or_default();
            assert!(error.contains(&format!("no widget `maskNew:{kind}` on screen")), "{reply}");
        }
        assert_eq!(h.app.ui.dialog, None);
        return;
    }
    assert_eq!(h.app.ui.dialog, Some(Dialog::SamModel { then: Some(("object".into(), "new".into())), error: None }));
    assert!(!h.app.session.segmenter.download_status().running, "nothing downloads without a yes");
    if h.app.session.segmenter.mirrors().is_empty() {
        // no location configured in this build: no Download button (only Close), and an agent
        // confirming anyway gets the reason; the dialog stays
        h.step();
        // …but a way to install it by hand: the guide, and the model folder (created on demand)
        assert!(h.app.widgets.iter().any(|(id, _)| id == "link:samHelp"), "no installation guide link");
        let shown = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let log = shown.clone();
        h.app.services.open_with = Some(Box::new(move |p: &str, editor: &str| {
            assert_eq!(editor, "", "open the model directory with the default application");
            log.lock().unwrap().push(p.to_string());
            Ok(())
        }));
        h.step();
        let r = h.request("ui.clickWidget", json!({"id": "button:samFolder"}), T);
        assert_eq!(r["ok"], true, "{r}");
        assert!(dir.is_dir(), "the model folder is created to be shown");
        assert_eq!(*shown.lock().unwrap(), vec![dir.to_string_lossy().to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
        let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
        assert_eq!(r["ok"], false, "{r}");
        let r = h.request("ui.dialog.confirm", json!({}), T);
        assert_eq!(r["ok"], false, "{r}");
        assert!(r["error"].as_str().unwrap_or_default().contains("LIGHTCRAFT_SAM3_MIRRORS"), "{r}");
        assert!(matches!(h.app.ui.dialog, Some(Dialog::SamModel { .. })), "stays open");
    } else {
        // with a mirror: Download starts it in the background (here it fails: nothing listens)
        let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    // (a frame with the message laid out, so the buttons are where they are drawn)
    h.step();
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "button:dialogCancel"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.dialog, None);
    // Describe asks too
    let r = h.request("ui.clickWidget", json!({"id": "maskNew:prompt"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.dialog, Some(Dialog::SamModel { then: Some(("prompt".into(), "new".into())), error: None }));
    assert_eq!(h.app.ui.describe, None);
    // a click command from an agent gets the not-installed error at once, and the app offers the model
    let e = h.app.run("mask.add", json!({"kind": "prompt", "text": "sky"})).unwrap_err();
    assert!(e.starts_with(lightcraft_engine::segment::NOT_INSTALLED), "{e}");
    assert!(develop(&h).masks.is_empty());
    assert!(t.elapsed() < SETTLE, "{:?}", t.elapsed());
}

#[test]
fn sky_without_the_model_uses_legacy_detection_without_a_setup_dialog() {
    let mut h = detail("panel.masking");
    if let Some(remote) = h.app.session.segmenter.remote_endpoint() {
        lightcraft_testkit::skip!(Model, "LIGHTCRAFT_SAM3_REMOTE is set ({remote}), so Sky uses the remote SAM 3 worker");
        return;
    }
    h.app.session.segmenter.dir = Some(std::env::temp_dir().join(format!("lc-sky-missing-{}", std::process::id())));
    click(&mut h, "maskNew:sky");
    assert_eq!(h.app.ui.dialog, None);
    assert_eq!(develop(&h).masks[0].components[0].shape, MaskShape::Sky);
    for (button, op) in [("button:maskAddComp", "add"), ("button:maskSubComp", "subtract")] {
        h.step();
        click(&mut h, button);
        click(&mut h, &format!("maskComp:{op}:sky"));
        assert_eq!(h.app.ui.dialog, None);
        let d = develop(&h);
        let c = d.masks[0].components.last().unwrap();
        assert_eq!(c.shape, MaskShape::Sky);
        assert_eq!(serde_json::to_value(c.op).unwrap(), json!(op));
    }
    assert_eq!(develop(&h).masks[0].components.len(), 3);
    assert!(!h.app.session.segmenter.busy());
    assert!(!h.app.session.segmenter.download_status().running);
    assert_eq!(h.app.ui.describe, None);
}

fn color_samples(h: &Headless) -> serde_json::Value {
    let d = develop(h);
    let m = d.masks.last().expect("a mask");
    let Some(MaskShape::ColorRange { samples, .. }) = m.components.iter().map(|c| &c.shape).find(|s| matches!(s, MaskShape::ColorRange { .. }))
    else {
        panic!("colour range")
    };
    serde_json::to_value(samples).expect("samples")
}

/// Same samples, up to sub-pixel rounding and the preview level sampled.
#[track_caller]
fn assert_close(a: &serde_json::Value, b: &serde_json::Value) {
    let flat = |v: &serde_json::Value| -> Vec<f64> {
        v.as_array().unwrap().iter().flat_map(|s| s.as_array().unwrap().iter().map(|x| x.as_f64().unwrap())).collect()
    };
    let (a, b) = (flat(a), flat(b));
    assert_eq!(a.len(), b.len());
    assert!(a.iter().zip(&b).all(|(x, y)| (x - y).abs() < 0.05), "{a:?} vs {b:?}");
}

#[test]
fn adding_radial_component_disarms_color_range_picker() {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "colorRange"}));
    h.app.ui.tool.clear();
    click(&mut h, "button:colorPick0");
    brush_at(&mut h, 0.25, 0.5);
    assert_eq!(color_samples(&h).as_array().map(Vec::len), Some(1));

    exec(&mut h, "mask.addComponent", json!({"kind": "radial", "op": "intersect", "center": [0.5, 0.5], "rx": 0.22, "ry": 0.22}));
    assert!(h.app.ui.tool.is_empty(), "adding a radial component disarms colour picking");

    let widget = "maskHandle:1:1:1";
    let rect = h.app.widgets.iter().find(|(id, _)| *id == widget).unwrap().1;
    let image = h.app.image_rect.unwrap();
    let q = rect.center();
    let (x, y) = ((q.x - image.left()) / image.width(), (q.y - image.top()) / image.height());
    pointer(&mut h, json!([{"kind": "down", "x": x, "y": y}, {"kind": "drag", "x": x + 0.05, "y": y}, {"kind": "up", "x": x + 0.05, "y": y}]));
    let MaskShape::Radial { rx, .. } = develop(&h).masks[0].components[1].shape else { panic!("radial") };
    assert!(rx > 0.22, "dragging a radial handle resizes the component: {rx}");
}

/// A gradient subtracted from (or intersected with) a brush mask while the brush is still armed
/// must be draggable: the brush took every press on the photo, so its handles were dead and each
/// drag painted a stroke instead.
#[test]
fn adding_a_gradient_to_a_brush_mask_disarms_the_brush() {
    for op in ["subtract", "intersect"] {
        let mut h = detail("panel.masking");
        exec(&mut h, "tool.brush", json!({"new": true}));
        assert_eq!(h.app.ui.tool, "brush", "the brush is armed");
        let strokes = |h: &Headless| match &develop(h).masks[0].components[0].shape {
            MaskShape::Brush { strokes } => strokes.len(),
            other => panic!("brush, got {other:?}"),
        };

        exec(&mut h, "mask.addComponent", json!({"kind": "radial", "op": op, "center": [0.5, 0.5], "rx": 0.22, "ry": 0.22}));
        assert!(h.app.ui.tool.is_empty(), "{op}: adding a radial component disarms the brush");

        let rect = h.app.widgets.iter().find(|(id, _)| id == "maskHandle:1:1:1").unwrap().1;
        let image = h.app.image_rect.unwrap();
        let q = rect.center();
        let (x, y) = ((q.x - image.left()) / image.width(), (q.y - image.top()) / image.height());
        pointer(&mut h, json!([{"kind": "down", "x": x, "y": y}, {"kind": "drag", "x": x + 0.05, "y": y}, {"kind": "up", "x": x + 0.05, "y": y}]));
        let MaskShape::Radial { rx, .. } = develop(&h).masks[0].components[1].shape else { panic!("radial") };
        assert!(rx > 0.22, "{op}: dragging a radial handle resizes the component: {rx}");
        assert_eq!(strokes(&h), 0, "{op}: the drag painted no brush stroke");
    }

    // a brush component of the brush's own kind keeps it armed
    let mut h = detail("panel.masking");
    exec(&mut h, "tool.brush", json!({"new": true}));
    exec(&mut h, "mask.addComponent", json!({"kind": "brush", "op": "subtract"}));
    assert_eq!(h.app.ui.tool, "brush", "Subtract > Brush keeps the brush armed");

    // an omitted kind is a brush, as in the engine: the brush stays armed for painting
    let mut h = detail("panel.masking");
    exec(&mut h, "tool.brush", json!({"new": true}));
    exec(&mut h, "mask.addComponent", json!({"op": "subtract"}));
    assert_eq!(h.app.ui.tool, "brush", "an omitted kind is a brush component and keeps the brush armed");
    assert!(matches!(develop(&h).masks[0].components[1].shape, MaskShape::Brush { .. }), "the engine adds a brush component when kind is omitted");
}

/// Every combination of an armed tool that takes the photo's presses (the colour-range eyedropper,
/// the brush, the Object tool) and a component kind added to the mask: the tool stays armed only
/// for a component of its own kind (an omitted kind is a brush, as in the engine); any other kind
/// disarms it, so that component's handles can be dragged (review of #3475).
#[test]
fn adding_a_component_disarms_the_tools_of_other_kinds() {
    const KINDS: [&str; 10] = ["brush", "linear", "radial", "sky", "subject", "background", "luminanceRange", "colorRange", "object", "prompt"];
    const AI: [&str; 5] = ["sky", "subject", "background", "object", "prompt"];
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.3, 0.5], "rx": 0.1, "ry": 0.1}));
    for tool in ["colorRange", "brush", "object"] {
        for kind in KINDS.iter().map(|k| Some(*k)).chain([None]) {
            h.app.ui.tool = tool.into();
            let mut p = json!({"op": "add"});
            if let Some(k) = kind {
                p["kind"] = json!(k);
            }
            let r = h.request("engine.execute", json!({"command": "mask.addComponent", "params": p}), T);
            if r["ok"] != true {
                // the AI kinds need a model this build may not have: a refused add changes nothing
                assert!(AI.contains(&kind.unwrap_or("brush")), "{tool}, {kind:?}: {r}");
                assert_eq!(h.app.ui.tool, tool, "{tool}, {kind:?}: a refused add leaves the tool armed");
                continue;
            }
            let keeps = kind.unwrap_or("brush") == tool;
            assert_eq!(h.app.ui.tool == tool, keeps, "{tool} armed, {kind:?} added: kept armed {}", h.app.ui.tool == tool);
            if !keeps {
                assert!(h.app.ui.tool.is_empty(), "{tool}, {kind:?}: disarmed, no other tool armed instead");
            }
        }
    }
    // a tool that doesn't take the photo's presses is left alone
    h.app.ui.tool = "lensBlurFocus".into();
    exec(&mut h, "mask.addComponent", json!({"kind": "radial", "op": "add"}));
    assert_eq!(h.app.ui.tool, "lensBlurFocus");
}

/// The Object tool takes every click on the photo and ignores drags, so a gradient added while it
/// is armed must disarm it: its handles were drawn but a drag on one did nothing.
#[test]
fn adding_a_gradient_while_the_object_tool_is_armed_disarms_it() {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.3, 0.5], "rx": 0.1, "ry": 0.1}));
    h.app.ui.tool = "object".into();

    exec(&mut h, "mask.addComponent", json!({"kind": "radial", "op": "subtract", "center": [0.5, 0.5], "rx": 0.22, "ry": 0.22}));
    assert!(h.app.ui.tool.is_empty(), "adding a radial component disarms the object tool");

    let rect = h.app.widgets.iter().find(|(id, _)| id == "maskHandle:1:1:1").unwrap().1;
    let image = h.app.image_rect.unwrap();
    let q = rect.center();
    let (x, y) = ((q.x - image.left()) / image.width(), (q.y - image.top()) / image.height());
    pointer(&mut h, json!([{"kind": "down", "x": x, "y": y}, {"kind": "drag", "x": x + 0.05, "y": y}, {"kind": "up", "x": x + 0.05, "y": y}]));
    let MaskShape::Radial { rx, .. } = develop(&h).masks[0].components[1].shape else { panic!("radial") };
    assert!(rx > 0.22, "dragging a radial handle resizes the component: {rx}");
}

/// Regression: the Colour Range "Pick" button armed the eyedropper, but with the Masking panel
/// open the loupe's clicks went to the mask overlay, so no sample was ever taken.
#[test]
fn color_range_pick_button_samples_the_photo() {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "colorRange"}));
    h.app.ui.tool.clear();
    h.settle(SETTLE);
    click(&mut h, "button:colorPick0");
    assert_eq!(h.app.ui.tool, "colorRange", "Pick arms the eyedropper");
    brush_at(&mut h, 0.25, 0.5);
    let ui_sample = color_samples(&h);
    assert_eq!(ui_sample.as_array().map(Vec::len), Some(1), "a click samples a colour");
    // the sample is the colour at that normalized point
    exec(&mut h, "mask.sampleColor", json!({"x": 0.25, "y": 0.5}));
    assert_close(&color_samples(&h), &ui_sample);
    // ⇧-click adds
    let r = h.request("ui.pointer", json!({"shift": true, "events": [{"kind": "down", "x": 0.7, "y": 0.2}, {"kind": "up", "x": 0.7, "y": 0.2}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(color_samples(&h).as_array().map(Vec::len), Some(2), "⇧-click adds a sample");

    // cropped and zoomed: the click samples the photo point under it
    exec(&mut h, "crop.set", json!({"rect": [0.2, 0.1, 0.9, 0.8]}));
    h.app.ui.zoom = crate::state::Zoom::Percent(200.0);
    h.app.ui.pan = (0.5, 0.5);
    h.settle(SETTLE);
    brush_at(&mut h, 0.5, 0.5);
    let ui_sample = color_samples(&h);
    assert_eq!(ui_sample.as_array().map(Vec::len), Some(1));
    // (the centre of the crop box, in normalized source coordinates)
    let c = develop(&h).crop.geometry.rect;
    exec(&mut h, "mask.sampleColor", json!({"x": (c.x0 + c.x1) / 2.0, "y": (c.y0 + c.y1) / 2.0}));
    assert_close(&color_samples(&h), &ui_sample); // a cropped, zoomed pick maps to the same frame point
    // Pick again ends picking
    click(&mut h, "button:colorPick0");
    assert!(h.app.ui.tool.is_empty());
    h.settle(SETTLE);
}

/// A photo with an empty colour range and the eyedropper armed.
fn color_range_armed() -> Headless {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "colorRange"}));
    h.app.ui.tool = "colorRange".into();
    h.settle(SETTLE);
    h
}

/// Drags the eyedropper from `a` to `b` (fractions of the photo on screen).
fn drag_area(h: &mut Headless, a: (f64, f64), b: (f64, f64), shift: bool) {
    let events = json!([{"kind": "down", "x": a.0, "y": a.1}, {"kind": "drag", "x": b.0, "y": b.1}, {"kind": "up", "x": b.0, "y": b.1}]);
    let r = h.request("ui.pointer", json!({"shift": shift, "events": events}), INPUT);
    assert_eq!(r["ok"], true, "{r}");
}

#[test]
fn color_range_drag_samples_the_area_under_it() {
    let mut h = color_range_armed();
    let area = json!({"x": 0.21, "y": 0.31, "x2": 0.63, "y2": 0.73});
    drag_area(&mut h, (0.21, 0.31), (0.63, 0.73), false);
    let dragged = color_samples(&h);
    exec(&mut h, "mask.sampleColor", area.clone());
    assert_close(&color_samples(&h), &dragged);

    // ⇧ keeps the earlier samples
    let first = json!({"x": 0.05, "y": 0.05});
    exec(&mut h, "mask.sampleColor", first.clone());
    let earlier = color_samples(&h);
    let mut add = area;
    add["add"] = json!(true);
    exec(&mut h, "mask.sampleColor", add);
    let expected = color_samples(&h);
    exec(&mut h, "mask.sampleColor", first);
    drag_area(&mut h, (0.21, 0.31), (0.63, 0.73), true);
    let got = color_samples(&h);
    assert_close(&got, &expected);
    assert_eq!(got[0], earlier[0]);
    assert!(got.as_array().unwrap().len() > 1, "{got}");
}

/// The samples of every Color Range of the last mask, by component.
fn samples_by_component(h: &Headless) -> Vec<Vec<[f64; 3]>> {
    let shape = |s: &MaskShape| if let MaskShape::ColorRange { samples, .. } = s { samples.clone() } else { vec![] };
    develop(h).masks.last().expect("a mask").components.iter().map(|c| shape(&c.shape)).collect()
}

/// Issue #6700: every Color Range of a mask has its own Pick button, but all of them sampled into the first one.
#[test]
fn color_range_pick_samples_into_the_component_it_was_pressed_on() {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "colorRange"}));
    exec(&mut h, "mask.sampleColor", json!({"x": 0.05, "y": 0.05}));
    exec(&mut h, "mask.addComponent", json!({"kind": "colorRange", "op": "add"}));
    h.settle(SETTLE);
    let first = samples_by_component(&h)[0].clone();
    click(&mut h, "button:colorPick1");
    assert_eq!(h.app.ui.tool, "colorRange", "Pick arms the eyedropper");
    brush_at(&mut h, 0.25, 0.5);
    let clicked = samples_by_component(&h);
    assert_eq!((clicked[0].clone(), clicked[1].len()), (first.clone(), 1), "a click samples into the second");
    drag_area(&mut h, (0.21, 0.31), (0.63, 0.73), true);
    let dragged = samples_by_component(&h);
    assert_eq!(dragged[0], first, "so does a rectangle");
    assert!(dragged[1].len() > 1, "{dragged:?}");

    // the other button moves the eyedropper instead of putting it down
    click(&mut h, "button:colorPick0");
    assert_eq!(h.app.ui.tool, "colorRange");
    brush_at(&mut h, 0.7, 0.2);
    let moved = samples_by_component(&h);
    assert_ne!(moved[0], first);
    assert_eq!(moved[1], dragged[1]);
}

#[test]
fn the_color_range_eyedropper_stays_on_its_component_as_others_come_and_go() {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "colorRange"}));
    exec(&mut h, "mask.addComponent", json!({"kind": "colorRange", "op": "add"}));
    h.settle(SETTLE);
    click(&mut h, "button:colorPick1");
    let sampled = |h: &mut Headless| {
        let before = samples_by_component(h);
        let r =
            h.request("ui.pointer", json!({"shift": true, "events": [{"kind": "down", "x": 0.7, "y": 0.2}, {"kind": "up", "x": 0.7, "y": 0.2}]}), T);
        assert_eq!(r["ok"], true, "{r}");
        let after = samples_by_component(h);
        (0..after.len()).filter(|k| after[*k] != before[*k]).collect::<Vec<_>>()
    };
    exec(&mut h, "mask.component", json!({"component": 0, "action": "duplicate"}));
    assert_eq!(sampled(&mut h), [2], "one more before it");
    exec(&mut h, "mask.component", json!({"component": 0, "action": "delete"}));
    assert_eq!(sampled(&mut h), [1], "one fewer before it");
    exec(&mut h, "mask.addComponent", json!({"kind": "colorRange", "op": "add"}));
    assert_eq!(sampled(&mut h), [2], "a Color Range added meanwhile is the one to sample");
    exec(&mut h, "mask.component", json!({"component": 2, "action": "delete"}));
    assert!(h.app.ui.tool.is_empty(), "with its component gone the eyedropper is put down");
}

/// It is what became of the mask that counts, not how the command that did it ended.
#[test]
fn the_color_range_eyedropper_follows_edits_that_were_not_saved_and_undos() {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "colorRange"}));
    exec(&mut h, "mask.sampleColor", json!({"x": 0.05, "y": 0.05}));
    exec(&mut h, "mask.addComponent", json!({"kind": "colorRange", "op": "add"}));
    h.settle(SETTLE);
    click(&mut h, "button:colorPick1");
    let target = |h: &Headless| crate::panels::masking::color_range_component(&h.app);
    let duplicate = json!({"component": 0, "action": "duplicate"});
    h.app.session.execute("mask.component", &duplicate).unwrap();
    let not_saved = crate::CommandError { message: "the disk is full".into(), kind: lightcraft_engine::ErrorKind::NotSaved };
    h.app.after_command("mask.component", &duplicate, &Err(not_saved));
    assert_eq!(target(&h), Some(2), "the copy came before it, though it could not be saved");
    exec(&mut h, "edit.undo", json!({}));
    assert_eq!((target(&h), h.app.ui.tool.as_str()), (Some(1), "colorRange"), "the undo took the copy away");
    // a Color Range added to a mask that is not selected is not the one to sample
    let first = h.app.session.active_mask.unwrap();
    exec(&mut h, "mask.add", json!({"kind": "colorRange"}));
    let second = h.app.session.active_mask.unwrap();
    exec(&mut h, "mask.select", json!({"id": first}));
    exec(&mut h, "mask.addComponent", json!({"id": second, "kind": "colorRange", "op": "add"}));
    assert_eq!(target(&h), Some(1));
    // the only component of a mask: the mask goes with it, and another one is selected
    exec(&mut h, "mask.add", json!({"kind": "colorRange"}));
    h.app.ui.tool.clear();
    h.settle(SETTLE);
    click(&mut h, "button:colorPick0");
    assert_eq!(h.app.ui.tool, "colorRange");
    exec(&mut h, "mask.component", json!({"component": 0, "action": "delete"}));
    assert!(h.app.ui.tool.is_empty(), "with its mask gone the eyedropper is put down");
}

/// The eyedropper armed for the second of a mask's two Color Ranges, which has no samples (`sampled`: the first has).
fn second_color_range_armed(sampled: bool) -> Headless {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "colorRange"}));
    if sampled {
        exec(&mut h, "mask.sampleColor", json!({"x": 0.05, "y": 0.05}));
    }
    exec(&mut h, "mask.addComponent", json!({"kind": "colorRange", "op": "add"}));
    h.settle(SETTLE);
    click(&mut h, "button:colorPick1");
    h
}

/// Another panel puts the eyedropper away and brings it back: its target is followed all the while.
#[test]
fn the_color_range_eyedropper_brought_back_by_a_panel_toggle_is_on_its_component() {
    let target = |h: &Headless| crate::panels::masking::color_range_component(&h.app);
    let mut h = second_color_range_armed(true);
    exec(&mut h, "mask.component", json!({"component": 0, "action": "delete"}));
    exec(&mut h, "panel.crop", json!({}));
    assert!(h.app.ui.tool.is_empty(), "Crop puts the eyedropper away");
    exec(&mut h, "edit.undo", json!({}));
    let r = h.request("ui.set", json!({"brushSize": 0.1}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, "panel.crop", json!({}));
    h.settle(SETTLE);
    assert_eq!(h.app.ui.tool, "colorRange");
    let before = samples_by_component(&h);
    brush_at(&mut h, 0.7, 0.2);
    let after = samples_by_component(&h);
    assert_eq!(after[0], before[0]);
    assert_ne!(after[1], before[1], "the click samples into the range whose button was pressed");
    // a range added meanwhile goes after it, also one that is the same
    let mut h = second_color_range_armed(false);
    exec(&mut h, "panel.crop", json!({}));
    exec(&mut h, "mask.addComponent", json!({"kind": "colorRange", "op": "add"}));
    exec(&mut h, "panel.crop", json!({}));
    assert_eq!((target(&h), h.app.ui.tool.as_str()), (Some(1), "colorRange"));
}

/// The eyedropper is in use on the selected mask: what becomes of the mask it was armed on earlier leaves it alone.
#[test]
fn losing_the_target_on_another_mask_keeps_the_color_range_eyedropper() {
    let mut h = second_color_range_armed(true);
    let first = h.app.session.active_mask.unwrap();
    exec(&mut h, "mask.add", json!({"kind": "colorRange"}));
    exec(&mut h, "mask.delete", json!({"id": first}));
    assert_eq!(h.app.ui.tool, "colorRange");
}

/// It stays on its component when another one leaves or comes back with no command that names it, and is put down when
/// it could be either of two.
#[test]
fn the_color_range_eyedropper_does_not_guess_its_component() {
    let target = |h: &Headless| crate::panels::masking::color_range_component(&h.app);
    for sampled in [true, false] {
        let mut h = second_color_range_armed(sampled);
        exec(&mut h, "mask.component", json!({"component": 0, "action": "delete"}));
        assert_eq!(target(&h), Some(0));
        exec(&mut h, "edit.undo", json!({}));
        assert_eq!(h.app.ui.tool == "colorRange", sampled, "two that are the same can't be told apart");
        assert!(!sampled || target(&h) == Some(1));
        // the undo of its own addition
        let mut h = second_color_range_armed(sampled);
        exec(&mut h, "edit.undo", json!({}));
        assert_eq!(samples_by_component(&h).len(), 1);
        assert!(h.app.ui.tool.is_empty(), "the range that is left is the other one");
    }
    // a background selection that failed takes its component away
    let mut h = second_color_range_armed(true);
    let photo = h.app.session.active().unwrap();
    let mut settings = (*h.app.session.develop_of(photo).unwrap()).clone();
    settings.masks[0].components.remove(0);
    h.app.session.set_develop(photo, settings, "Subject").unwrap();
    let polled = lightcraft_engine::segment::Polled { changed: true, ..Default::default() };
    h.app.apply_ai_mask_results(&egui::Context::default(), 0.0, polled);
    assert_eq!((target(&h), h.app.ui.tool.as_str()), (Some(0), "colorRange"));
    // another library, whose photo and mask have the same ids
    let mut h = second_color_range_armed(true);
    let of = |h: &Headless| (h.app.session.active(), h.app.session.active_mask);
    let before = of(&h);
    h.app.session = lightcraft_engine::Session::with_demo();
    h.app.session.execute("mask.add", &json!({"kind": "colorRange"})).unwrap();
    h.app.session.execute("mask.addComponent", &json!({"kind": "colorRange", "op": "add"})).unwrap();
    assert_eq!((of(&h), target(&h)), (before, Some(0)), "the first, as for any mask no button was clicked for");
}

/// Pasted edits can have a mask with the same id and as many components.
#[test]
fn a_paste_of_another_range_puts_the_color_range_eyedropper_down() {
    let target = |h: &Headless| crate::panels::masking::color_range_component(&h.app);
    let mut h = second_color_range_armed(true);
    exec(&mut h, "develop.copy", json!({"groups": ["masks"]}));
    exec(&mut h, "develop.paste", json!({}));
    assert_eq!((target(&h), h.app.ui.tool.as_str()), (Some(1), "colorRange"), "the same mask");
    exec(&mut h, "mask.sampleColor", json!({"component": 1, "x": 0.7, "y": 0.2}));
    assert_eq!((target(&h), h.app.ui.tool.as_str()), (Some(1), "colorRange"));
    exec(&mut h, "develop.paste", json!({}));
    assert_eq!(samples_by_component(&h).len(), 2);
    assert!(h.app.ui.tool.is_empty(), "a pasted range is not the one whose button was clicked");
    // a paste that waited for a selection brings another range in its place
    let mut h = second_color_range_armed(true);
    let photo = h.app.session.active().unwrap();
    let mut settings = (*h.app.session.develop_of(photo).unwrap()).clone();
    settings.masks[0].components.swap(0, 1);
    h.app.session.set_develop(photo, settings, "Paste Settings").unwrap();
    let polled = lightcraft_engine::segment::Polled { changed: true, ..Default::default() };
    h.app.apply_ai_mask_results(&egui::Context::default(), 0.0, polled);
    assert!(h.app.ui.tool.is_empty());
    // or one that is the same, and another like it in place of the first
    let mut h = second_color_range_armed(true);
    let mut settings = (*h.app.session.develop_of(photo).unwrap()).clone();
    settings.masks[0].components[0] = settings.masks[0].components[1].clone();
    h.app.session.set_develop(photo, settings, "Paste Settings").unwrap();
    let polled = lightcraft_engine::segment::Polled { changed: true, ..Default::default() };
    h.app.apply_ai_mask_results(&egui::Context::default(), 0.0, polled);
    assert!(h.app.ui.tool.is_empty(), "either of the two could be it");
}

/// Its samples would go to the mask's first Color Range.
#[test]
fn a_color_range_made_another_shape_puts_its_eyedropper_down() {
    let mut h = second_color_range_armed(true);
    let shape = json!({"kind": "luminanceRange", "lo": 0.2, "hi": 0.8, "lo_feather": 0.1, "hi_feather": 0.1});
    exec(&mut h, "mask.update", json!({"component": 1, "shape": shape}));
    assert_eq!(samples_by_component(&h).len(), 2);
    assert!(h.app.ui.tool.is_empty());
}

/// Taking a paste back brings the other range again, which the button of the pasted one was not clicked for.
#[test]
fn a_paste_taken_back_or_done_again_puts_the_color_range_eyedropper_down() {
    let target = |h: &Headless| (crate::panels::masking::color_range_component(&h.app), h.app.ui.tool.clone());
    let armed = (Some(1), "colorRange".to_owned());
    for steps in [["edit.undo", "edit.redo"], ["history.previous", "history.next"]] {
        let mut h = second_color_range_armed(true);
        exec(&mut h, "develop.copy", json!({"groups": ["masks"]}));
        exec(&mut h, "mask.sampleColor", json!({"component": 1, "x": 0.7, "y": 0.2}));
        exec(&mut h, "develop.paste", json!({}));
        for id in steps {
            h.settle(SETTLE);
            click(&mut h, "button:colorPick1");
            assert_eq!(target(&h), armed);
            exec(&mut h, id, json!({}));
            assert_eq!(samples_by_component(&h).len(), 2);
            assert!(h.app.ui.tool.is_empty(), "{id} of a paste");
        }
    }
    // its own samples are still its own
    let mut h = second_color_range_armed(true);
    exec(&mut h, "mask.sampleColor", json!({"component": 1, "x": 0.7, "y": 0.2}));
    for id in ["edit.undo", "edit.redo"] {
        let before = samples_by_component(&h);
        exec(&mut h, id, json!({}));
        assert_ne!(samples_by_component(&h), before);
        assert_eq!(target(&h), armed, "{id} of a sample");
    }
}

/// The undo of its addition also brings back a selection that failed since, so there are as many components as before.
#[test]
fn an_undo_past_a_failed_selection_puts_the_color_range_eyedropper_down() {
    let mut h = second_color_range_armed(true);
    exec(&mut h, "mask.sampleColor", json!({"component": 1, "x": 0.7, "y": 0.2}));
    let photo = h.app.session.active().unwrap();
    let mut settings = (*h.app.session.develop_of(photo).unwrap()).clone();
    let mut subject = settings.masks[0].components[0].clone();
    subject.shape = MaskShape::Subject;
    settings.masks[0].components.insert(1, subject);
    h.app.session.set_develop(photo, settings, "Edit").unwrap();
    exec(&mut h, "mask.addComponent", json!({"kind": "colorRange", "op": "add"}));
    // the selection fails: its component goes, with no undo step
    let mut settings = (*h.app.session.develop_of(photo).unwrap()).clone();
    settings.masks[0].components.remove(1);
    h.app.session.set_develop(photo, settings, "Subject").unwrap();
    h.app.session.undo.pop();
    let polled = lightcraft_engine::segment::Polled { changed: true, ..Default::default() };
    h.app.apply_ai_mask_results(&egui::Context::default(), 0.0, polled);
    assert_eq!((crate::panels::masking::color_range_component(&h.app), h.app.ui.tool.as_str()), (Some(2), "colorRange"));
    exec(&mut h, "edit.undo", json!({}));
    assert_eq!(samples_by_component(&h).len(), 3);
    assert!(h.app.ui.tool.is_empty(), "its range is gone");
}

#[test]
fn a_paste_of_two_ranges_like_it_puts_the_color_range_eyedropper_down() {
    let mut h = second_color_range_armed(true);
    let photo = h.app.session.active().unwrap();
    let mut settings = (*h.app.session.develop_of(photo).unwrap()).clone();
    let components = &mut settings.masks[0].components;
    components.extend([components[1].clone(), components[0].clone()]);
    h.app.session.set_develop(photo, settings, "Edit").unwrap();
    exec(&mut h, "develop.copy", json!({"groups": ["masks"]}));
    exec(&mut h, "edit.undo", json!({}));
    h.app.ui.tool.clear();
    h.settle(SETTLE);
    click(&mut h, "button:colorPick1");
    assert_eq!(h.app.ui.tool, "colorRange");
    exec(&mut h, "develop.paste", json!({}));
    assert_eq!(samples_by_component(&h).len(), 4);
    assert!(h.app.ui.tool.is_empty(), "either of the two could be it");
}

#[test]
fn the_color_area_method_runs_only_an_area_sample() {
    let mut h = color_range_armed();
    let method = "engine.executeWithColorArea";
    let area = json!({"command": "mask.sampleColor", "params": {"x": 0.21, "y": 0.31, "x2": 0.63, "y2": 0.73}});
    let r = h.request(method, area, INPUT);
    assert_eq!(r["ok"], true, "{r}");
    assert!(r["result"]["added"].as_u64().unwrap() >= 1, "{r}");
    let before = color_samples(&h);
    for request in [json!({"command": "mask.sampleColor", "params": {"x": 0.2, "y": 0.3}}), json!({"command": "edit.undo", "params": {"x2": 0.5}})] {
        let r = h.request(method, request, INPUT);
        assert_eq!(r["ok"], false, "{r}");
    }
    assert_eq!(color_samples(&h), before, "a refused request changes nothing");
}

#[test]
fn escape_gives_up_only_the_color_range_rectangle() {
    let mut h = color_range_armed();
    brush_at(&mut h, 0.05, 0.05);
    let before = color_samples(&h);
    let view = h.app.ui.view;
    pointer(&mut h, json!([{"kind": "down", "x": 0.2, "y": 0.3}, {"kind": "drag", "x": 0.6, "y": 0.7}]));
    let r = h.request("ui.key", json!({"key": "Escape"}), T);
    assert_eq!(r["ok"], true, "{r}");
    pointer(&mut h, json!([{"kind": "drag", "x": 0.7, "y": 0.8}, {"kind": "up", "x": 0.7, "y": 0.8}]));
    assert_eq!(color_samples(&h), before, "a cancelled rectangle samples nothing");
    assert_eq!(h.app.ui.tool, "colorRange", "the eyedropper stays armed");
    assert_eq!(h.app.ui.view, view);
    drag_area(&mut h, (0.2, 0.3), (0.6, 0.7), false);
    assert_ne!(color_samples(&h), before, "the next drag samples");
}

#[test]
fn color_range_drag_maps_through_crop_and_zoom() {
    let mut h = color_range_armed();
    exec(&mut h, "crop.set", json!({"rect": [0.2, 0.1, 0.9, 0.8]}));
    h.app.ui.zoom = crate::state::Zoom::Percent(200.0);
    h.app.ui.pan = (0.5, 0.5);
    h.settle(SETTLE);
    drag_area(&mut h, (0.47, 0.47), (0.53, 0.53), false);
    let dragged = color_samples(&h);
    let c = develop(&h).crop.geometry.rect;
    let (x, y) = (|f: f64| c.x0 + f * (c.x1 - c.x0), |f: f64| c.y0 + f * (c.y1 - c.y0));
    exec(&mut h, "mask.sampleColor", json!({"x": x(0.47), "y": y(0.47), "x2": x(0.53), "y2": y(0.53)}));
    assert_close(&color_samples(&h), &dragged);
}

/// Puts each press-and-release, from `a` to `b` on screen, into one batch of input, as a slow frame
/// does. The framework hands one frame the release of one and the press of the next.
fn flicks_in_one_batch(h: &mut Headless, flicks: &[(egui::Pos2, egui::Pos2)]) {
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    for &(a, b) in flicks {
        h.events.extend([egui::Event::PointerMoved(a), button(a, true), egui::Event::PointerMoved(b), button(b, false)]);
    }
    h.settle(SETTLE);
}

#[test]
fn color_range_presses_sharing_a_slow_frame_sample_their_own_places() {
    let mut h = color_range_armed();
    let image = h.app.image_rect.unwrap();
    let at = |x: f32, y: f32| image.lerp_inside(egui::vec2(x, y));
    let area = |x: f64, y: f64, x2: f64, y2: f64| json!({"x": x, "y": y, "x2": x2, "y2": y2});
    // two flicks: each samples its own rectangle
    let undo = h.app.session.undo.len();
    flicks_in_one_batch(&mut h, &[(at(0.05, 0.05), at(0.3, 0.3)), (at(0.55, 0.55), at(0.8, 0.8))]);
    assert_eq!(h.app.session.undo.len(), undo + 2, "each flick samples");
    let got = color_samples(&h);
    exec(&mut h, "mask.sampleColor", area(0.55, 0.55, 0.8, 0.8));
    assert_close(&got, &color_samples(&h));
    // two clicks: the first samples where it was, not where the second went down
    let undo = h.app.session.undo.len();
    flicks_in_one_batch(&mut h, &[(at(0.2, 0.2), at(0.2, 0.2)), (at(0.7, 0.7), at(0.7, 0.7))]);
    assert_eq!(h.app.session.undo.len(), undo + 2, "each click samples");
    exec(&mut h, "edit.undo", json!({}));
    let first = color_samples(&h);
    exec(&mut h, "mask.sampleColor", json!({"x": 0.2, "y": 0.2}));
    assert_eq!(first, color_samples(&h));
}

#[test]
fn a_color_range_flick_from_the_navigator_samples_nothing() {
    let mut h = color_range_armed();
    exec(&mut h, "view.zoom100", json!({}));
    let nav = h.app.widgets.iter().rev().find(|(w, _)| *w == "canvas:navigator").map(|(_, r)| *r).expect("navigator shown when zoomed");
    let from = nav.left_top() - egui::vec2(250.0, 250.0);
    let flick = (from, from + egui::vec2(150.0, 150.0));
    flicks_in_one_batch(&mut h, &[flick]);
    let alone = color_samples(&h);
    exec(&mut h, "edit.undo", json!({}));
    let undo = h.app.session.undo.len();
    // the frame that lets go of the flick on the photo also holds the press on the navigator
    flicks_in_one_batch(&mut h, &[flick, (nav.center(), from)]);
    assert_eq!(h.app.session.undo.len(), undo + 1, "one sample is taken");
    assert_eq!(color_samples(&h), alone, "and it is the rectangle flicked on the photo");
}

#[test]
fn a_color_range_drag_does_not_move_to_a_mask_selected_after_its_press() {
    let mut h = color_range_armed();
    let first = develop(&h).masks[0].id;
    exec(&mut h, "mask.add", json!({"kind": "colorRange"}));
    let second = develop(&h).masks[1].id;
    exec(&mut h, "mask.select", json!({"id": first}));
    h.app.ui.tool = "colorRange".into();
    h.settle(SETTLE);
    let undo = h.app.session.undo.len();
    pointer(&mut h, json!([{"kind": "down", "x": 0.2, "y": 0.3}]));
    exec(&mut h, "mask.select", json!({"id": second}));
    h.app.ui.tool = "colorRange".into();
    pointer(&mut h, json!([{"kind": "drag", "x": 0.6, "y": 0.7}, {"kind": "up", "x": 0.6, "y": 0.7}]));
    assert_eq!(h.app.session.undo.len(), undo, "nothing is sampled");
}

#[test]
fn a_selected_develop_slider_accepts_wheel_nudges() {
    let mut h = detail("panel.edit");
    // the demo may open on the Edit panel already, which `panel.edit` then toggles shut
    let r = h.request("ui.set", json!({"right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let name = "slider:light.exposure";
    let panel = h.app.widgets.iter().find(|(id, _)| id == "panel:right_panel").unwrap().1;
    let track = h.app.widgets.iter().find(|(id, _)| id == name).unwrap().1;
    assert!(panel.contains(track.center()), "slider must be visible before interaction");

    let result = h.request("ui.clickWidget", json!({"id": name, "fx": 0.5}), T);
    assert_eq!(result["ok"], true, "{result}");
    let before = lightcraft_develop::controls::get(&develop(&h), "light.exposure").expect("exposure");

    // A wheel event over the selected control adjusts exposure instead of
    // scrolling the right sidebar (an unselected slider leaves scrolling alone).
    // (120 points is more than one notch, `theme::WHEEL_LINE_POINTS`; egui smooths it over a few frames)
    let result = h.request("ui.scroll", json!({"dy": 120.0}), T);
    assert_eq!(result["ok"], true, "{result}");
    for _ in 0..10 {
        h.step();
    }
    let after = lightcraft_develop::controls::get(&develop(&h), "light.exposure").expect("exposure");
    assert!(after > before, "selected exposure did not increase: {before} -> {after}");
    for _ in 0..40 {
        h.step();
    }
    let before_leaving = develop(&h).light.exposure;
    // Leaving the row disarms wheel edits, but must not take keyboard arrows away.
    h.request("ui.move", json!({"x": panel.left() - 10.0, "y": track.center().y}), T);
    h.request("ui.hoverWidget", json!({"id": name}), T);
    // More than a full notch: disarming dropped the wheel remainder, so this alone would edit it.
    h.request("ui.scroll", json!({"dy": -240.0}), T);
    for _ in 0..40 {
        h.step();
    }
    assert_eq!(develop(&h).light.exposure, before_leaving, "returning to a slider while scrolling must not edit it (issue #1355)");
    h.request("ui.move", json!({"x": panel.left() - 10.0, "y": track.center().y}), T);
    h.request("ui.key", json!({"key": "ArrowUp"}), T);
    assert!(develop(&h).light.exposure > before_leaving, "keyboard adjustment survives leaving the slider");

    // Scroll back to the top, then explicitly select it again to re-enable wheel nudges. (`panel:right_panel` spans the
    // whole dock column, whose group pads its scrolling body by 8 pt: the wheel goes 16 pt in, over the body's bar.)
    h.request("ui.move", json!({"x": panel.right() - 16.0, "y": panel.center().y}), T);
    h.request("ui.scroll", json!({"dy": 600.0}), T);
    for _ in 0..40 {
        h.step();
    }
    click(&mut h, name);
    let before_reselecting = develop(&h).light.exposure;
    h.request("ui.scroll", json!({"dy": 120.0}), T);
    for _ in 0..40 {
        h.step();
    }
    assert!(develop(&h).light.exposure > before_reselecting, "a new click re-enables wheel adjustment");
}

/// Scrolling sideways over a slider adjusts it without selecting it first: a trackpad swipe
/// right raises the value, left lowers it, and Shift+wheel (sideways scrolling with a mouse) does
/// the same. A mostly vertical swipe still scrolls the panel and leaves the slider alone.
#[test]
fn sideways_scrolling_adjusts_the_slider_under_the_pointer() {
    let mut h = detail("panel.edit");
    let r = h.request("ui.set", json!({"right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let exposure = |h: &Headless| lightcraft_develop::controls::get(&develop(h), "light.exposure").expect("exposure");
    let scroll = |h: &mut Headless, params: serde_json::Value| {
        // the pointer rests on the track, the slider is not clicked
        let r = h.request("ui.hoverWidget", json!({"id": "slider:light.exposure"}), T);
        assert_eq!(r["ok"], true, "{r}");
        let before = exposure(h);
        let r = h.request("ui.scroll", params, T);
        assert_eq!(r["ok"], true, "{r}");
        for _ in 0..10 {
            h.step();
        }
        exposure(h) - before
    };
    assert!(scroll(&mut h, json!({"dx": 120.0})) > 0.0, "a swipe right raises the value");
    assert!(scroll(&mut h, json!({"dx": -120.0})) < 0.0, "a swipe left lowers it");
    assert!(scroll(&mut h, json!({"dy": 120.0, "shift": true})) > 0.0, "Shift+wheel scrolls sideways");
    let undo = h.app.session.undo.len();
    assert_eq!(scroll(&mut h, json!({"dx": 30.0, "dy": -120.0})), 0.0, "a mostly vertical swipe leaves the slider alone");
    assert_eq!(h.app.session.undo.len(), undo);
}

/// Issue #517: a fast brush stroke (pointer samples several brush widths apart) shows on the photo
/// while the button is held as the continuous, feathered band it will be once committed, not as
/// separate dabs at the samples with gaps between them.
#[test]
fn a_fast_brush_stroke_shows_without_gaps_before_the_button_is_released() {
    let mut h = detail("panel.masking");
    h.settle(SETTLE);
    exec(&mut h, "tool.brush", json!({"new": true}));
    let r = h.request("ui.set", json!({"brushSize": 0.03, "brushFeather": 50.0, "brushFlow": 100.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    // the photo before painting, and where a normalized image point is on screen
    pointer(&mut h, json!([{"kind": "move", "x": 0.02, "y": 0.02}]));
    h.settle(SETTLE);
    let photo = h.paint();
    let img = h.app.image_rect.expect("the photo is on screen");
    let ppp = h.pixels_per_point;
    let px = |im: &egui::ColorImage, x: f32, y: f32| {
        let (sx, sy) = (((img.left() + x * img.width()) * ppp) as usize, ((img.top() + y * img.height()) * ppp) as usize);
        let c = im.pixels[sy * im.size[0] + sx];
        [c.r() as f32, c.g() as f32, c.b() as f32]
    };
    // a drag that starts (past egui's drag threshold, at `a`) and then moves fast: samples far
    // apart, button held
    let (a, b, c) = ((0.17_f32, 0.4_f32), (0.5_f32, 0.4_f32), (0.85_f32, 0.4_f32));
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.15, "y": a.1}, {"kind": "drag", "x": a.0, "y": a.1}, {"kind": "drag", "x": b.0, "y": b.1}, {"kind": "drag", "x": c.0, "y": c.1}]),
    );
    assert!(matches!(h.app.gesture, Some(crate::panels::detail::Gesture::Brush { .. })), "still painting");
    let held = h.paint();
    let [r0, g0, b0] = h.app.ui.mask_overlay_color.map(|v| v as f32);
    let op = h.app.ui.mask_overlay_opacity / 100.0;
    // along the centreline between the samples (away from the cursor ring at the last one), the
    // overlay colour at full coverage over the photo
    let mut gaps = vec![];
    for i in 1..=74 {
        let x = a.0 + (c.0 - a.0) * i as f32 / 80.0;
        let p = px(&photo, x, a.1);
        let want = [p[0] + (r0 - p[0]) * op, p[1] + (g0 - p[1]) * op, p[2] + (b0 - p[2]) * op];
        let got = px(&held, x, a.1);
        if (0..3).any(|k| (got[k] - want[k]).abs() > 12.0) {
            gaps.push((x, got, want));
        }
    }
    assert!(gaps.is_empty(), "the live stroke has gaps: {} of 74 points, first {:?}", gaps.len(), gaps.first());
    pointer(&mut h, json!([{"kind": "up", "x": c.0, "y": c.1}]));
    let d = develop(&h);
    let MaskShape::Brush { strokes } = &d.masks[0].components[0].shape else { panic!("brush") };
    assert!(strokes[0].points.len() >= 3, "{strokes:?}");
    // committed: the rendered overlay covers what the live stroke did, feather included
    h.settle(SETTLE);
    let done = h.paint();
    for (x, y) in [(0.3, a.1), (0.6, a.1), (0.3, a.1 + 0.02), (0.6, a.1 - 0.025), (0.45, a.1 + 0.06)] {
        let (l, k) = (px(&held, x, y), px(&done, x, y));
        assert!((0..3).all(|i| (l[i] - k[i]).abs() < 24.0), "live {l:?} vs committed {k:?} at ({x}, {y})");
    }
}

/// Density caps the stroke being painted as it caps the committed one (#4005): at Density 40 the
/// live overlay is 40 % of the full-coverage tint, and the committed stroke matches it.
#[test]
fn a_reduced_density_stroke_shows_at_its_density_while_held() {
    let mut h = detail("panel.masking");
    h.settle(SETTLE);
    exec(&mut h, "tool.brush", json!({"new": true}));
    let r = h.request("ui.set", json!({"brushSize": 0.03, "brushFeather": 50.0, "brushFlow": 100.0, "brushDensity": 40.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    let y = 0.4;
    let (photo, held) = hold_fast_stroke(&mut h, y);
    let col = h.app.ui.mask_overlay_color.map(|v| v as f32);
    let op = h.app.ui.mask_overlay_opacity / 100.0 * 0.4;
    let off: Vec<_> = photo.iter().zip(&held).filter(|(p, l)| (0..3).any(|k| (l[k] - (p[k] + (col[k] - p[k]) * op)).abs() > 12.0)).collect();
    assert!(off.is_empty(), "{} of 74 points off the 40 % tint, first {:?}", off.len(), off.first());
    pointer(&mut h, json!([{"kind": "up", "x": 0.85, "y": y}]));
    // (the committed mask's pin sits on the stroke)
    h.app.ui.mask_pins = false;
    h.settle(SETTLE);
    let done = stroke_centreline(&h, y);
    for (l, k) in held.iter().zip(&done) {
        assert!((0..3).all(|i| (l[i] - k[i]).abs() < 24.0), "live {l:?} vs committed {k:?}");
    }
}

/// Process V15 (and V16, the same for this Feather 0 brush): a Flow 25 stroke shows while the button
/// is held as it will once committed, both adding Flow per brush radius travelled (#4045): partly
/// covered along its centre, not almost fully.
#[test]
fn a_low_flow_stroke_shows_as_it_will_be_committed() {
    let mut h = detail("panel.masking");
    h.settle(SETTLE);
    exec(&mut h, "tool.brush", json!({"new": true}));
    let r = h.request("ui.set", json!({"brushSize": 0.03, "brushFeather": 0.0, "brushFlow": 25.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    let y = 0.4;
    let (photo, held) = hold_fast_stroke(&mut h, y);
    let col = h.app.ui.mask_overlay_color.map(|v| v as f32);
    let op = h.app.ui.mask_overlay_opacity / 100.0;
    // the tint along the centreline: about 1 − 0.75² of full coverage, not the 90 % of a flow per dab
    let cover: Vec<f32> = photo.iter().zip(&held).map(|(p, l)| (l[0] - p[0]) / ((col[0] - p[0]) * op)).collect();
    let mid = cover[cover.len() / 2];
    assert!((mid - 0.4375).abs() < 0.08, "live coverage {mid}");
    pointer(&mut h, json!([{"kind": "up", "x": 0.85, "y": y}]));
    // (the committed mask's pin sits on the stroke)
    h.app.ui.mask_pins = false;
    h.settle(SETTLE);
    let done = stroke_centreline(&h, y);
    for (l, k) in held.iter().zip(&done) {
        assert!((0..3).all(|i| (l[i] - k[i]).abs() < 24.0), "live {l:?} vs committed {k:?}");
    }
}

/// What the photo shows along the centreline of [`hold_fast_stroke`]'s stroke at height `y`, away
/// from the cursor ring at its end.
fn stroke_centreline(h: &Headless, y: f32) -> Vec<[f32; 3]> {
    let im = h.paint();
    let img = h.app.image_rect.expect("the photo is on screen");
    let ppp = h.pixels_per_point;
    (1..=74)
        .map(|i| {
            let x = 0.17 + (0.85 - 0.17) * i as f32 / 80.0;
            let (sx, sy) = (((img.left() + x * img.width()) * ppp) as usize, ((img.top() + y * img.height()) * ppp) as usize);
            let c = im.pixels[sy * im.size[0] + sx];
            [c.r() as f32, c.g() as f32, c.b() as f32]
        })
        .collect()
}

/// The fast stroke of the #517 test at height `y`, with the button still held: its centreline
/// before painting and while painting.
fn hold_fast_stroke(h: &mut Headless, y: f32) -> (Vec<[f32; 3]>, Vec<[f32; 3]>) {
    pointer(h, json!([{"kind": "move", "x": 0.02, "y": 0.02}]));
    h.settle(SETTLE);
    let photo = stroke_centreline(h, y);
    pointer(
        h,
        json!([{"kind": "down", "x": 0.15, "y": y}, {"kind": "drag", "x": 0.17, "y": y}, {"kind": "drag", "x": 0.5, "y": y}, {"kind": "drag", "x": 0.85, "y": y}]),
    );
    assert!(matches!(h.app.gesture, Some(crate::panels::detail::Gesture::Brush { .. })), "still painting");
    (photo, stroke_centreline(h, y))
}

/// The centreline points (photo, held) where the stroke being painted changes the photo.
fn tinted(photo: &[[f32; 3]], held: &[[f32; 3]]) -> Vec<([f32; 3], [f32; 3])> {
    photo.iter().zip(held).filter(|(p, l)| (0..3).any(|k| (p[k] - l[k]).abs() > 6.0)).map(|(p, l)| (*p, *l)).collect()
}

/// Issue #2549: with the mask overlay hidden (a mask slider hid it, or O) or a colour overlay at
/// opacity 0, the stroke being painted doesn't tint the photo either, so dodging and burning is
/// judged on the live effect. The all-masks overlay still
/// shows it, as it will the committed stroke.
#[test]
fn a_brush_stroke_is_not_tinted_while_the_mask_overlay_is_hidden() {
    let mut h = detail("panel.masking");
    h.settle(SETTLE);
    exec(&mut h, "tool.brush", json!({"new": true}));
    let r = h.request("ui.set", json!({"brushSize": 0.03, "brushFeather": 50.0, "brushFlow": 100.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    // dodging: brighten the new, still empty mask first (which hides the overlay), then paint
    exec(&mut h, "mask.adjust", json!({"values": {"exposure": 1.0}}));
    assert!(!h.app.ui.mask_overlay, "a mask slider hides the overlay");
    // An untinted stroke can still change the pixels: it develops the photo live.
    let (photo, _) = hold_fast_stroke(&mut h, 0.3);
    assert!(h.app.brush_live.is_none(), "when O is off the live brush draws no tint");
    assert_eq!(crate::panels::detail::view_overlay(&h.app, &develop(&h)), lightcraft_pipeline::Overlay::None);
    pointer(&mut h, json!([{"kind": "up", "x": 0.85, "y": 0.3}]));
    let d = develop(&h);
    let MaskShape::Brush { strokes } = &d.masks[0].components[0].shape else { panic!("brush") };
    assert!(strokes[0].points.len() >= 3, "{strokes:?}");
    assert!(!h.app.ui.mask_overlay, "painting leaves the overlay hidden");
    // committed: the stroke brightens the photo
    h.settle(SETTLE);
    let luma = |c: &[[f32; 3]]| c.iter().map(|p| p[0] + p[1] + p[2]).sum::<f32>() / c.len() as f32;
    let done = stroke_centreline(&h, 0.3);
    assert!(luma(&done) > luma(&photo) + 30.0, "committed {} vs before {}", luma(&done), luma(&photo));

    // O shows the overlay again, but a colour overlay at opacity 0 shows nothing of the committed
    // strokes, nor of the one being painted
    let r = h.request("ui.key", json!({"key": "o"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.ui.mask_overlay, "O shows the overlay");
    exec(&mut h, "view.maskOverlayColor", json!({"opacity": 0}));
    let _ = hold_fast_stroke(&mut h, 0.45);
    assert!(h.app.brush_live.is_none(), "an overlay at opacity zero draws no live tint");
    assert!(matches!(crate::panels::detail::view_overlay(&h.app, &develop(&h)), lightcraft_pipeline::Overlay::Mask { opacity: 0, .. }));
    pointer(&mut h, json!([{"kind": "up", "x": 0.85, "y": 0.45}]));

    // O hides it again, at its usual opacity
    exec(&mut h, "view.maskOverlayColor", json!({"opacity": 50}));
    let r = h.request("ui.key", json!({"key": "o"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(!h.app.ui.mask_overlay, "O hides the overlay");
    let _ = hold_fast_stroke(&mut h, 0.6);
    assert!(h.app.brush_live.is_none(), "hiding the overlay with O draws no live tint");
    assert_eq!(crate::panels::detail::view_overlay(&h.app, &develop(&h)), lightcraft_pipeline::Overlay::None);
    pointer(&mut h, json!([{"kind": "up", "x": 0.85, "y": 0.6}]));

    // the all-masks overlay shows every mask's region, so the stroke being painted is tinted as it
    // will be once committed
    exec(&mut h, "view.maskOverlayAll", json!({}));
    assert!(h.app.ui.mask_overlay_all && !h.app.ui.mask_overlay);
    let (photo, held) = hold_fast_stroke(&mut h, 0.75);
    let [r0, g0, b0] = h.app.ui.mask_overlay_color.map(|v| v as f32);
    let op = h.app.ui.mask_overlay_opacity / 100.0;
    for (p, got) in photo.iter().zip(&held) {
        let want = [p[0] + (r0 - p[0]) * op, p[1] + (g0 - p[1]) * op, p[2] + (b0 - p[2]) * op];
        assert!((0..3).all(|k| (got[k] - want[k]).abs() <= 12.0), "the all-masks overlay tints the stroke: {got:?} vs {want:?}");
    }
    pointer(&mut h, json!([{"kind": "up", "x": 0.85, "y": 0.75}]));
    assert_eq!(develop(&h).masks.len(), 1, "every stroke went into the one mask");

    assert_hidden_brush_stays_untinted_in_all_masks(&mut h);
}

// A hidden mask and the stroke being painted into it stay absent from the all-masks overlay.
fn assert_hidden_brush_stays_untinted_in_all_masks(h: &mut Headless) {
    let id = develop(h).masks[0].id;
    exec(h, "mask.visible", json!({"id": id, "visible": false}));
    let _ = hold_fast_stroke(h, 0.9);
    // Compare the same settled, held stroke. A before-stroke image can use a different render.
    h.settle(SETTLE);
    let settings = develop(h);
    assert_eq!(h.app.session.active_mask, Some(id));
    assert!(!settings.masks.iter().find(|m| m.id == id).expect("painted mask").visible);
    assert!(h.app.brush_live.is_none(), "the hidden mask paints no live tint");
    assert_eq!(crate::panels::detail::view_overlay(&h.app, &settings), lightcraft_pipeline::Overlay::None);
    let with_all = stroke_centreline(h, 0.9);
    let image_rect = h.app.image_rect;
    exec(h, "view.maskOverlayAll", json!({}));
    assert!(!h.app.ui.mask_overlay_all);
    h.settle(SETTLE);
    assert_eq!(h.app.image_rect, image_rect);
    assert_eq!(develop(h), settings, "the comparison didn't change the stroke");
    assert!(matches!(h.app.gesture, Some(crate::panels::detail::Gesture::Brush { .. })), "both samples are still painting");
    let without_all = stroke_centreline(h, 0.9);
    let t = tinted(&without_all, &with_all);
    assert!(t.is_empty(), "All Masks changes a stroke into a hidden mask: {} of 74 points, first {:?}", t.len(), t.first());
    pointer(h, json!([{"kind": "up", "x": 0.85, "y": 0.9}]));
}

#[test]
fn effect_dropdown_applies_saves_and_shows_the_matching_effect() {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "radial"}));
    exec(&mut h, "mask.adjust", json!({"values": {"exposure": 0.7, "shadows": 25, "amount": 80}}));
    h.step();
    // save the mask's sliders from the menu (the New Effect Preset dialog)
    click(&mut h, "dropdown:maskEffect");
    click(&mut h, "maskEffectMenu:save");
    let mut dlg = h.app.ui.dialog.take().expect("the save dialog opens");
    match &mut dlg {
        crate::state::Dialog::SaveEffect { name, .. } => *name = "Lift".into(),
        d => panic!("the save dialog opens: {d:?}"),
    }
    let r = crate::panels::dialogs::confirm_dialog(&mut h.app, &dlg);
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(h.app.session.mask_effects.len(), 1);
    // change the sliders, then pick the effect again: sliders back, Amount kept
    exec(&mut h, "mask.adjust", json!({"values": {"exposure": -1, "clarity": 40, "amount": 50}}));
    h.step();
    click(&mut h, "dropdown:maskEffect");
    click(&mut h, "maskEffect:Lift");
    let a = develop(&h).masks.last().expect("a mask").adjust;
    assert_eq!((a.exposure, a.shadows, a.clarity, a.amount), (0.7, 25.0, 0.0, 50.0));
    assert_eq!(exec(&mut h, "mask.effects", json!({}))["current"], "Lift");
}

#[test]
fn legacy_sky_says_so_once_per_session() {
    let mut h = detail("panel.masking");
    if h.app.session.segmenter.remote_endpoint().is_some() || !lightcraft_engine::segment::Segmenter::AVAILABLE {
        lightcraft_testkit::skip!(Feature, "Sky only falls back with a notice in a SAM build with no remote worker");
        return;
    }
    h.app.session.segmenter.dir = Some(std::env::temp_dir().join(format!("lc-sky-notice-{}", std::process::id())));
    let toast = |h: &Headless| h.app.ui.toast.as_ref().map(|t| t.0.clone());
    // a stored SAM sky mask used no fallback, and doesn't use up the notice
    let seg = lightcraft_develop::SegMask::from_logits(4, &[8.0; 16]);
    h.app.ui.toast = None; // opening the Masking panel says so
    exec(&mut h, "mask.add", json!({"kind": "sky", "seg": seg}));
    assert_eq!(toast(&h), None);
    exec(&mut h, "mask.add", json!({"kind": "sky"}));
    assert!(toast(&h).is_some_and(|t| t.contains("SAM 3")), "{:?}", toast(&h));
    h.app.ui.toast = None;
    exec(&mut h, "mask.add", json!({"kind": "sky"}));
    exec(&mut h, "mask.addComponent", json!({"kind": "sky", "op": "add"}));
    assert_eq!(toast(&h), None, "said once per session");
    assert_eq!(develop(&h).masks.last().unwrap().components[1].shape, MaskShape::Sky);
    // a new session says it again
    h.app.ui.legacy_sky_noticed = false;
    exec(&mut h, "mask.add", json!({"kind": "sky"}));
    assert!(toast(&h).is_some());
}

#[test]
fn the_sky_button_shows_the_legacy_notice_long_enough_to_read() {
    let mut h = detail("panel.masking");
    if h.app.session.segmenter.remote_endpoint().is_some() || !lightcraft_engine::segment::Segmenter::AVAILABLE {
        lightcraft_testkit::skip!(Feature, "Sky only falls back with a notice in a SAM build with no remote worker");
        return;
    }
    h.app.session.segmenter.dir = Some(std::env::temp_dir().join(format!("lc-sky-button-{}", std::process::id())));
    h.app.ui.toast = None;
    click(&mut h, "maskNew:sky");
    h.step();
    let (text, until, _) = h.app.ui.toast.clone().expect("the click left a notice");
    assert!(text.contains("SAM 3"), "{text}");
    assert!(until - h.app.tick_now() > 4.0, "{}", until - h.app.tick_now());
}

#[test]
fn sam_sky_component_rows_read_sky_like_legacy_ones() {
    use crate::panels::masking::component_label;
    use lightcraft_develop::{MaskComponent, MaskOp};
    let comp = |shape| MaskComponent { name: None, op: MaskOp::Add, invert: false, shape };
    let prompt = |text: &str| MaskShape::Prompt { text: text.into(), seg: None, detail: vec![], edge: 0.0 };
    assert_eq!(component_label(&comp(MaskShape::Sky)), "Sky");
    assert_eq!(component_label(&comp(prompt("sky"))), "Sky");
    assert_eq!(component_label(&comp(prompt("red car"))), "“red car”");
    let named = MaskComponent { name: Some("Clouds".into()), ..comp(prompt("sky")) };
    assert_eq!(component_label(&named), "Clouds");
}

/// #2311: picking Linear or Radial Gradient creates nothing; a drag on the photo draws the mask, as in Lightroom.
/// A linear gradient starts where the drag began and ends where it ended; a radial one is centred where it began
/// and reaches the pointer. The whole drag is one undo step, and the tool is put down after it.
#[test]
fn a_gradient_is_drawn_by_dragging_on_the_photo() {
    let mut h = detail("panel.masking");
    click(&mut h, "maskNew:linear");
    assert!(develop(&h).masks.is_empty(), "picking the tool places no mask");
    assert_eq!(h.app.ui.tool, "draw:linear");
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.3, "y": 0.2}, {"kind": "drag", "x": 0.4, "y": 0.4},
        {"kind": "drag", "x": 0.6, "y": 0.7}, {"kind": "up", "x": 0.6, "y": 0.7}]),
    );
    let d = develop(&h);
    assert_eq!(d.masks.len(), 1, "the drag makes one mask");
    let MaskShape::Linear { start, end } = d.masks[0].components[0].shape.clone() else { panic!("linear") };
    assert!((start.x - 0.3).abs() < 0.005 && (start.y - 0.2).abs() < 0.005, "{start:?}");
    assert!((end.x - 0.6).abs() < 0.005 && (end.y - 0.7).abs() < 0.005, "{end:?}");
    assert_eq!(h.app.session.active_mask, Some(d.masks[0].id));
    assert!(h.app.ui.tool.is_empty(), "the tool is put down: a drag now edits the gradient");
    exec(&mut h, "edit.undo", json!({}));
    assert!(develop(&h).masks.is_empty(), "one undo removes the drawn gradient");
    exec(&mut h, "edit.redo", json!({}));
    assert_eq!(develop(&h).masks, d.masks);

    click(&mut h, "maskNew:radial");
    assert_eq!(develop(&h).masks.len(), 1, "picking the tool places no mask");
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.5, "y": 0.5}, {"kind": "drag", "x": 0.6, "y": 0.55},
        {"kind": "drag", "x": 0.7, "y": 0.6}, {"kind": "up", "x": 0.7, "y": 0.6}]),
    );
    let d = develop(&h);
    assert_eq!(d.masks.len(), 2);
    let MaskShape::Radial { center, rx, ry, angle, .. } = d.masks[1].components[0].shape.clone() else { panic!("radial") };
    // radii in long-edge units
    let img = h.app.image_rect.unwrap();
    let long = img.width().max(img.height()) as f64;
    assert!((center.x - 0.5).abs() < 0.005 && (center.y - 0.5).abs() < 0.005, "{center:?}");
    assert!((rx - 0.2 * img.width() as f64 / long).abs() < 0.005, "{rx}");
    assert!((ry - 0.1 * img.height() as f64 / long).abs() < 0.005, "{ry}");
    assert_eq!(angle, 0.0);
    assert!(h.app.ui.tool.is_empty());
    exec(&mut h, "edit.undo", json!({}));
    assert_eq!(develop(&h).masks.len(), 1, "one undo removes the drawn ellipse");
}

/// #2311: a click that doesn't drag makes no gradient, keeps the tool, and says again how to draw one, rather than
/// doing nothing anyone can see.
#[test]
fn a_click_without_a_drag_says_how_to_draw_the_gradient() {
    let mut h = detail("panel.masking");
    let hint = crate::i18n::tr("Drag on the photo to draw the gradient · Esc cancels").to_string();
    for kind in ["linear", "radial"] {
        click(&mut h, &format!("maskNew:{kind}"));
        h.app.ui.toast = None;
        pointer(&mut h, json!([{"kind": "down", "x": 0.4, "y": 0.4}, {"kind": "up", "x": 0.4, "y": 0.4}]));
        assert!(develop(&h).masks.is_empty(), "{kind}: a click makes no gradient");
        assert_eq!(h.app.ui.tool, format!("draw:{kind}"), "{kind}: the tool stays picked");
        assert_eq!(h.app.ui.toast.as_ref().map(|t| t.0.clone()), Some(hint.clone()), "{kind}");
        exec(&mut h, "tool.none", json!({}));
    }
}

/// #2311: the modifier keys draw as in Lightroom Classic. ⌥ / Alt draws a radial gradient from a corner of its
/// bounding box, and a linear one out from where the drag began, both ways; ⇧ makes the ellipse a circle and keeps the
/// linear gradient horizontal or vertical.
#[test]
fn modifier_keys_draw_gradients_as_lightroom_does() {
    let mut h = detail("panel.masking");
    let img = h.app.image_rect.unwrap();
    let long = img.width().max(img.height()) as f64;
    // a normalized unit across and down the photo, in long-edge units
    let (ux, uy) = (img.width() as f64 / long, img.height() as f64 / long);
    let draw = |h: &mut Headless, kind: &str, from: (f64, f64), to: (f64, f64), keys: serde_json::Value| {
        click(h, &format!("maskNew:{kind}"));
        let mid = ((from.0 + to.0) / 2.0, (from.1 + to.1) / 2.0);
        let mut req = json!({"events": [{"kind": "down", "x": from.0, "y": from.1}, {"kind": "drag", "x": mid.0, "y": mid.1},
            {"kind": "drag", "x": to.0, "y": to.1}, {"kind": "up", "x": to.0, "y": to.1}]});
        for (k, v) in keys.as_object().unwrap() {
            req[k] = v.clone();
        }
        let r = h.request("ui.pointer", req, T);
        assert_eq!(r["ok"], true, "{r}");
        develop(h).masks.last().unwrap().components[0].shape.clone()
    };
    let near = |a: f64, b: f64| (a - b).abs() < 0.005;

    // ⌥: the drag spans the ellipse's bounding box
    let MaskShape::Radial { center, rx, ry, .. } = draw(&mut h, "radial", (0.3, 0.3), (0.5, 0.7), json!({"alt": true})) else { panic!("radial") };
    assert!(near(center.x, 0.4) && near(center.y, 0.5), "{center:?}");
    assert!(near(rx, 0.1 * ux) && near(ry, 0.2 * uy), "{rx} {ry}");
    // ⇧: a circle centred where the drag began, as wide as the drag's longer side
    let MaskShape::Radial { center, rx, ry, .. } = draw(&mut h, "radial", (0.5, 0.5), (0.7, 0.6), json!({"shift": true})) else { panic!("radial") };
    assert!(near(center.x, 0.5) && near(center.y, 0.5), "{center:?}");
    assert!(near(rx, ry) && near(rx, (0.2 * ux).max(0.1 * uy)), "{rx} {ry}");
    // ⌥: out from where the drag began, as far back as forwards
    let MaskShape::Linear { start, end } = draw(&mut h, "linear", (0.5, 0.5), (0.6, 0.7), json!({"alt": true})) else { panic!("linear") };
    assert!(near(start.x, 0.4) && near(start.y, 0.3) && near(end.x, 0.6) && near(end.y, 0.7), "{start:?} {end:?}");
    // ⇧: straight down, as the drag is nearer vertical than horizontal
    let MaskShape::Linear { start, end } = draw(&mut h, "linear", (0.3, 0.3), (0.35, 0.6), json!({"shift": true})) else { panic!("linear") };
    assert!(near(start.x, 0.3) && near(start.y, 0.3) && near(end.x, 0.3) && near(end.y, 0.6), "{start:?} {end:?}");
    assert_eq!(develop(&h).masks.len(), 4, "a mask for each drag");
}

/// #2311: Add / Subtract ▸ Linear or Radial Gradient pick the tool too; a drag draws the component into the
/// selected mask, and Esc puts the tool down. `tool.linear` (L) without `draw` places a gradient at once, as before,
/// and answers with it, so scripts that read `activeMask` keep working (review of #3988).
#[test]
fn gradient_shortcuts_and_components_wait_for_a_drag() {
    use lightcraft_develop::MaskOp;
    let mut h = detail("panel.masking");
    let r = h.request("engine.execute", json!({"command": "tool.linear", "params": {}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let placed = develop(&h).masks.first().map(|m| m.id).expect("tool.linear places a gradient at once");
    assert_eq!(r["result"]["activeMask"], json!(placed), "{r}");
    exec(&mut h, "edit.undo", json!({}));
    assert!(develop(&h).masks.is_empty());
    exec(&mut h, "tool.linear", json!({"draw": true}));
    h.step();
    assert_eq!(h.app.ui.tool, "draw:linear", "`draw` picks the tool");
    assert!(develop(&h).masks.is_empty(), "and places nothing");
    h.request("ui.key", json!({"key": "escape"}), T);
    h.step();
    assert!(h.app.ui.tool.is_empty(), "Esc puts it down");
    pointer(&mut h, json!([{"kind": "down", "x": 0.3, "y": 0.3}, {"kind": "drag", "x": 0.5, "y": 0.5}, {"kind": "up", "x": 0.5, "y": 0.5}]));
    assert!(develop(&h).masks.is_empty(), "a drag without the tool draws nothing");

    exec(&mut h, "mask.add", json!({"kind": "luminanceRange"}));
    click(&mut h, "button:maskSubComp");
    click(&mut h, "maskComp:subtract:linear");
    assert_eq!(develop(&h).masks[0].components.len(), 1, "picking it adds nothing yet");
    assert_eq!(h.app.ui.tool, "draw:linear:subtract");
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.5, "y": 0.1}, {"kind": "drag", "x": 0.5, "y": 0.3},
        {"kind": "up", "x": 0.5, "y": 0.3}]),
    );
    let d = develop(&h);
    assert_eq!(d.masks.len(), 1, "a component, not a new mask");
    let c = &d.masks[0].components;
    assert_eq!(c.len(), 2);
    assert_eq!(c[1].op, MaskOp::Subtract);
    let MaskShape::Linear { start, end } = c[1].shape.clone() else { panic!("linear") };
    assert!((start.y - 0.1).abs() < 0.005 && (end.y - 0.3).abs() < 0.005, "{start:?} {end:?}");
    exec(&mut h, "edit.undo", json!({}));
    assert_eq!(develop(&h).masks[0].components.len(), 1, "one undo step");

    // a bad op, and one that isn't a string at all, are refused before the tool changes: with nothing picked, and
    // with another gradient picked, which stays
    for picked in ["", "draw:linear"] {
        if !picked.is_empty() {
            exec(&mut h, "tool.linear", json!({"draw": true}));
        }
        for op in [json!("xor"), json!(5), json!(true)] {
            let r = h.request("engine.execute", json!({"command": "tool.radial", "params": {"op": op, "draw": true}}), T);
            assert_eq!(r["ok"], false, "{op}: {r}");
            assert_eq!(h.app.ui.tool, picked, "{op}: a bad op changes no tool");
        }
        // a `draw` that isn't true or false, and an `op` without `draw: true`, are refused too: neither places a gradient
        let masks = develop(&h).masks;
        for params in [json!({"draw": "yes"}), json!({"draw": 1}), json!({"op": "add"}), json!({"op": "add", "draw": false})] {
            let r = h.request("engine.execute", json!({"command": "tool.radial", "params": params}), T);
            assert_eq!(r["ok"], false, "{params}: {r}");
            assert_eq!(h.app.ui.tool, picked, "{params}: changes no tool");
            assert_eq!(develop(&h).masks, masks, "{params}: places nothing");
        }
    }
}

/// Review of #3988: on a photo whose pixels a lens correction moves, the drawn gradient's handles sit where the
/// drag began and ended on screen (a new mask's coordinates are on the photo, before the correction).
#[test]
fn a_drawn_gradient_lands_under_the_drag_on_a_warped_photo() {
    let mut h = detail("panel.masking");
    exec(&mut h, "develop.set", json!({"control": "optics.distortion", "value": 60}));
    h.step();
    let img = h.app.image_rect.unwrap();
    let at = |x: f32, y: f32| img.min + egui::vec2(x * img.width(), y * img.height());
    let handle = |h: &Headless, mask: u32, i: usize| {
        h.app.widgets.iter().find(|(w, _)| *w == format!("maskHandle:{mask}:0:{i}")).map(|(_, r)| r.center()).expect("the handle is drawn")
    };
    click(&mut h, "maskNew:linear");
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.2, "y": 0.2}, {"kind": "drag", "x": 0.3, "y": 0.3},
        {"kind": "drag", "x": 0.6, "y": 0.7}, {"kind": "up", "x": 0.6, "y": 0.7}]),
    );
    h.step();
    let id = develop(&h).masks.last().expect("a mask").id;
    assert!((handle(&h, id, 0) - at(0.2, 0.2)).length() < 2.0, "start at the press: {:?} vs {:?}", handle(&h, id, 0), at(0.2, 0.2));
    assert!((handle(&h, id, 1) - at(0.6, 0.7)).length() < 2.0, "end at the release");
    exec(&mut h, "edit.undo", json!({}));
    assert!(develop(&h).masks.is_empty(), "one undo step");
}

/// A mask O hid stays hidden after O shows another mask: selecting it again doesn't bring it back.
#[test]
fn a_mask_hidden_with_o_stays_hidden_after_o_shows_another() {
    use lightcraft_pipeline::Overlay;
    let mut h = detail("panel.masking");
    let shown = |h: &Headless| matches!(crate::panels::detail::view_overlay(&h.app, &develop(h)), Overlay::Mask { .. });
    exec(&mut h, "mask.add", json!({"kind": "linear", "start": [0.5, 0.2], "end": [0.5, 0.7]}));
    let a = h.app.session.active_mask.unwrap();
    h.request("ui.key", json!({"key": "o"}), T);
    assert!(!shown(&h), "A hidden");
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.4, 0.5], "rx": 0.2, "ry": 0.2}));
    exec(&mut h, "mask.adjust", json!({"values": {"exposure": 0.5}}));
    h.app.ui.mask_hover = None;
    h.app.ui.mask_hover_prev = None;
    assert!(!shown(&h), "B has settings: its effect shows");
    h.request("ui.key", json!({"key": "o"}), T);
    assert!(shown(&h), "O shows B's overlay");
    exec(&mut h, "mask.select", json!({"id": a}));
    h.app.ui.mask_hover = None;
    h.app.ui.mask_hover_prev = None;
    assert!(!shown(&h), "A is still hidden");
    h.settle(SETTLE);
}

/// The all-masks overlay waits while an AI selection is computed: its stand-in would look like the
/// result.
#[test]
fn the_all_masks_overlay_waits_for_an_ai_selection() {
    use lightcraft_develop::{Mask, MaskComponent, MaskOp, MaskShape};
    use lightcraft_geom::Point;
    let component = |shape| MaskComponent { name: None, op: MaskOp::Add, invert: false, shape };
    let linear = component(MaskShape::Linear { start: Point::new(0.5, 0.2), end: Point::new(0.5, 0.7) });
    let mut d = lightcraft_develop::DevelopSettings::default();
    d.masks.push(Mask { id: 1, components: vec![linear], visible: true, ..Default::default() });
    assert!(crate::panels::detail::all_masks_showable(&d, true));
    let object = component(MaskShape::Object { hint: vec![Point::new(0.5, 0.5)], exclude: Vec::new(), seg: None, detail: Vec::new(), edge: 0.0 });
    d.masks.push(Mask { id: 2, components: vec![object], visible: true, ..Default::default() });
    assert!(!crate::panels::detail::all_masks_showable(&d, true), "an Object selection is being computed");
    assert!(crate::panels::detail::all_masks_showable(&d, false), "nothing is computing");
}

/// A deleted mask's id goes to the next new mask: O having hid the deleted one's overlay says nothing about the
/// new one (CodeRabbit on #2920).
#[test]
fn a_new_mask_with_a_deleted_masks_id_shows_its_overlay() {
    use lightcraft_pipeline::Overlay;
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "linear", "start": [0.5, 0.2], "end": [0.5, 0.7]}));
    let mask = h.app.session.active_mask.unwrap();
    let shown = |h: &Headless| matches!(crate::panels::detail::view_overlay(&h.app, &develop(h)), Overlay::Mask { .. });
    h.request("ui.key", json!({"key": "o"}), T);
    assert!(!shown(&h));
    crate::panels::masking::delete_mask(&mut h.app, None);
    assert!(h.app.ui.mask_overlay_hidden.is_empty(), "forgotten with the mask");
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.4, 0.5], "rx": 0.2, "ry": 0.2}));
    assert_eq!(h.app.session.active_mask, Some(mask), "the same id again");
    h.app.ui.mask_hover = None;
    h.app.ui.mask_hover_prev = None;
    assert!(shown(&h), "the new mask shows");
    h.settle(SETTLE);
}

/// Undo taking a new mask away frees its id the same way: O having hid its overlay says nothing about the next
/// new mask (CodeRabbit on #2920).
#[test]
fn a_new_mask_after_undoing_a_hidden_one_shows_its_overlay() {
    use lightcraft_pipeline::Overlay;
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "linear", "start": [0.5, 0.2], "end": [0.5, 0.7]}));
    let mask = h.app.session.active_mask.unwrap();
    let shown = |h: &Headless| matches!(crate::panels::detail::view_overlay(&h.app, &develop(h)), Overlay::Mask { .. });
    h.request("ui.key", json!({"key": "o"}), T);
    assert!(!shown(&h));
    exec(&mut h, "edit.undo", json!({}));
    assert!(develop(&h).masks.iter().all(|m| m.id != mask), "the mask is undone");
    assert!(h.app.ui.mask_overlay_hidden.is_empty(), "forgotten with the mask");
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.4, 0.5], "rx": 0.2, "ry": 0.2}));
    assert_eq!(h.app.session.active_mask, Some(mask), "the same id again");
    h.app.ui.mask_hover = None;
    h.app.ui.mask_hover_prev = None;
    assert!(shown(&h), "the new mask shows");
    h.settle(SETTLE);
}

/// Painting on a mask that has settings shows its effect as it is painted (the stroke goes to the
/// photo live, one undo step), never the red stroke; a mask without settings, or O, still shows the
/// red stroke while painting (found in an evening of real editing).
#[test]
fn painting_a_mask_with_settings_shows_its_effect_not_red() {
    let mut h = detail("panel.masking");
    h.settle(SETTLE);
    exec(&mut h, "tool.brush", json!({"new": true}));
    h.app.ui.brush_auto_mask = false;
    let strokes = |h: &Headless, mid: u32| -> Vec<usize> {
        develop(h)
            .masks
            .iter()
            .find(|m| m.id == mid)
            .map(|m| {
                m.components.iter().filter_map(|c| if let MaskShape::Brush { strokes } = &c.shape { Some(strokes.len()) } else { None }).collect()
            })
            .unwrap_or_default()
    };
    // no settings: the red stroke while painting
    pointer(&mut h, json!([{"kind": "down", "x": 0.2, "y": 0.5}, {"kind": "drag", "x": 0.25, "y": 0.5}, {"kind": "drag", "x": 0.3, "y": 0.5}]));
    assert!(h.app.brush_live.is_some(), "a mask without settings shows the red stroke");
    pointer(&mut h, json!([{"kind": "up", "x": 0.3, "y": 0.5}]));
    let mid = h.app.session.active_mask.expect("the brush mask");
    assert_eq!(strokes(&h, mid), vec![1]);
    // with settings: no red; the stroke is on the photo while painted, one undo step
    exec(&mut h, "mask.adjust", json!({"values": {"exposure": 1.0}}));
    assert_eq!(h.app.ui.tool, "brush", "the brush stays armed on its mask");
    pointer(&mut h, json!([{"kind": "down", "x": 0.2, "y": 0.7}, {"kind": "drag", "x": 0.25, "y": 0.7}, {"kind": "drag", "x": 0.3, "y": 0.7}]));
    assert!(h.app.brush_live.is_none(), "no red stroke on a mask with settings");
    assert_eq!(strokes(&h, mid), vec![2], "the stroke shows its effect on the photo while painted");
    assert!(h.app.session.interaction.is_some(), "one undo step stays open while painting");
    pointer(&mut h, json!([{"kind": "up", "x": 0.3, "y": 0.7}]));
    h.step();
    assert_eq!(strokes(&h, mid), vec![2]);
    assert!(h.app.session.interaction.is_none());
    exec(&mut h, "edit.undo", json!({}));
    assert_eq!(strokes(&h, mid), vec![1], "one undo removes the whole stroke");
    // O shows the overlay on purpose: the red stroke again
    exec(&mut h, "view.maskOverlay", json!({"show": true}));
    pointer(&mut h, json!([{"kind": "down", "x": 0.2, "y": 0.3}, {"kind": "drag", "x": 0.25, "y": 0.3}, {"kind": "drag", "x": 0.3, "y": 0.3}]));
    assert!(h.app.brush_live.is_some(), "O: the overlay colour while painting");
    pointer(&mut h, json!([{"kind": "up", "x": 0.3, "y": 0.3}]));
    h.settle(SETTLE);
}

/// On a mask with settings the stroke goes to the photo while painted: at the Density set, so the
/// effect doesn't show at full strength and drop to the set density on release.
#[test]
fn a_live_stroke_on_a_mask_with_settings_carries_the_brush_density() {
    let mut h = detail("panel.masking");
    h.settle(SETTLE);
    exec(&mut h, "tool.brush", json!({"new": true}));
    h.app.ui.brush_auto_mask = false;
    brush_at(&mut h, 0.2, 0.5);
    exec(&mut h, "mask.adjust", json!({"values": {"exposure": 1.0}}));
    let r = h.request("ui.set", json!({"brushDensity": 40.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    let last = |h: &Headless| {
        develop(h).masks.last().and_then(|m| {
            m.components.iter().rev().find_map(|c| if let MaskShape::Brush { strokes } = &c.shape { strokes.last().cloned() } else { None })
        })
    };
    pointer(&mut h, json!([{"kind": "down", "x": 0.2, "y": 0.7}, {"kind": "drag", "x": 0.25, "y": 0.7}, {"kind": "drag", "x": 0.3, "y": 0.7}]));
    assert!(matches!(h.app.gesture, Some(crate::panels::detail::Gesture::Brush { live: Some(_), .. })), "a live stroke");
    let held = last(&h).expect("the stroke is on the photo while painted");
    assert!(held.density < 100.0, "while painted: density {}", held.density);
    pointer(&mut h, json!([{"kind": "up", "x": 0.3, "y": 0.7}]));
    h.settle(SETTLE);
    assert_eq!(last(&h).map(|s| s.density), Some(held.density), "the release keeps the density shown while painting");
}

/// A live stroke the photo refused (here: more pressure values than points) is not live: the release
/// adds it as a new stroke instead of replacing the mask's previous one (CodeRabbit on #2920).
#[test]
fn a_refused_live_stroke_does_not_replace_the_previous_stroke() {
    let mut h = detail("panel.masking");
    h.settle(SETTLE);
    exec(&mut h, "tool.brush", json!({"new": true}));
    h.app.ui.brush_auto_mask = false;
    brush_at(&mut h, 0.2, 0.5);
    exec(&mut h, "mask.adjust", json!({"values": {"exposure": 1.0}}));
    let before = develop(&h).masks.last().map(|m| m.components.clone());
    let p = |x: f64| lightcraft_geom::Point::new(x, 0.7);
    h.app.gesture = Some(crate::panels::detail::Gesture::Brush { points: vec![p(0.2), p(0.3)], pressure: vec![1.0; 3], live: None });
    h.step();
    assert!(matches!(h.app.gesture, Some(crate::panels::detail::Gesture::Brush { live: None, .. })), "a refused stroke must not count as live");
    assert!(h.app.session.interaction.is_none(), "the refused stroke's undo step is closed");
    assert_eq!(develop(&h).masks.last().map(|m| m.components.clone()), before, "the previous stroke is untouched");
    h.app.gesture = None;
    h.settle(SETTLE);
}

/// Another tool chosen while a live Brush stroke is open (a gradient's key mid-stroke) ends the stroke first: the
/// new mask is a step of its own, not folded into the "Brush" step (CodeRabbit on #2920).
#[test]
fn a_gradient_chosen_mid_stroke_is_its_own_undo_step() {
    let mut h = detail("panel.masking");
    h.settle(SETTLE);
    exec(&mut h, "tool.brush", json!({"new": true}));
    h.app.ui.brush_auto_mask = false;
    brush_at(&mut h, 0.2, 0.5);
    exec(&mut h, "mask.adjust", json!({"values": {"exposure": 1.0}}));
    pointer(&mut h, json!([{"kind": "down", "x": 0.2, "y": 0.7}, {"kind": "drag", "x": 0.25, "y": 0.7}, {"kind": "drag", "x": 0.3, "y": 0.7}]));
    assert!(matches!(h.app.gesture, Some(crate::panels::detail::Gesture::Brush { live: Some(_), .. })), "a live stroke");
    let masks = develop(&h).masks.len();
    exec(&mut h, "tool.linear", json!({}));
    assert!(h.app.gesture.is_none(), "the stroke ended");
    assert!(h.app.session.interaction.is_none(), "its undo step closed");
    assert_eq!(develop(&h).masks.len(), masks + 1);
    exec(&mut h, "edit.undo", json!({}));
    assert_eq!(develop(&h).masks.len(), masks, "one undo takes the gradient alone");
    pointer(&mut h, json!([{"kind": "up", "x": 0.3, "y": 0.7}]));
    h.settle(SETTLE);
}

/// A stroke that never went live (its mask has no settings) still ends when another tool is chosen
/// mid-stroke: back on the brush, the next stroke starts afresh instead of carrying on from it
/// (CodeRabbit on #2920).
#[test]
fn a_tool_chosen_mid_stroke_drops_a_stroke_that_was_not_live() {
    let mut h = detail("panel.masking");
    h.settle(SETTLE);
    exec(&mut h, "tool.brush", json!({"new": true}));
    h.app.ui.brush_auto_mask = false;
    pointer(&mut h, json!([{"kind": "down", "x": 0.2, "y": 0.5}, {"kind": "drag", "x": 0.25, "y": 0.5}, {"kind": "drag", "x": 0.3, "y": 0.5}]));
    assert!(matches!(h.app.gesture, Some(crate::panels::detail::Gesture::Brush { live: None, .. })), "a stroke, not live");
    exec(&mut h, "tool.linear", json!({}));
    assert!(h.app.gesture.is_none(), "the stroke is dropped");
    assert!(h.app.brush_live.is_none());
    pointer(&mut h, json!([{"kind": "up", "x": 0.3, "y": 0.5}]));
    exec(&mut h, "tool.brush", json!({}));
    pointer(&mut h, json!([{"kind": "down", "x": 0.6, "y": 0.4}, {"kind": "drag", "x": 0.65, "y": 0.4}]));
    let first = match &h.app.gesture {
        Some(crate::panels::detail::Gesture::Brush { points, .. }) => points.first().map(|p| p.x),
        _ => None,
    };
    assert!(first.is_some_and(|x| x > 0.5), "the next stroke starts where it was painted: {first:?}");
    pointer(&mut h, json!([{"kind": "up", "x": 0.65, "y": 0.4}]));
    h.settle(SETTLE);
}

/// The overlay falls back to the last frame's hovered mask while this frame's panels set the new one, so a frame in
/// which the hovered row or pin changed (or the pointer left them) asks for one more: the overlay follows the
/// pointer at once, not at the next input (CodeRabbit on #2920).
#[test]
fn a_frame_whose_hovered_mask_changed_asks_for_another() {
    let mut h = detail("panel.masking");
    let row = Some((lightcraft_catalog::PhotoId(1), 1));
    let asks = |h: &mut Headless, now, before| {
        h.app.ui.mask_hover = now;
        h.app.ui.mask_hover_prev = before;
        // (a settled context: its own first frames asked for, so only this frame's request counts)
        let ctx = egui::Context::default();
        for _ in 0..3 {
            ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        }
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = asked.clone();
        ctx.set_request_repaint_callback(move |_| seen.store(true, std::sync::atomic::Ordering::Relaxed));
        h.app.repaint_on_mask_hover_change(&ctx);
        asked.load(std::sync::atomic::Ordering::Relaxed)
    };
    assert!(asks(&mut h, row, None), "onto a row");
    assert!(asks(&mut h, None, row), "off it");
    assert!(asks(&mut h, Some((lightcraft_catalog::PhotoId(1), 2)), row), "onto another");
    assert!(!asks(&mut h, row, row), "resting on the same row");
    assert!(!asks(&mut h, None, None), "nowhere near");
}

/// Picking another mask or another photo (also with the arrow keys), Undo, or a Brush request that makes a new mask
/// while a live Brush stroke is held ends the stroke first: its next live update or its release can't replace the
/// picked mask's strokes, the stroke before the undone one, or start a mask on the new photo, and the pointer
/// still held paints nothing more until it is let go (CodeRabbit on #2920).
#[test]
fn picking_another_mask_or_photo_mid_stroke_ends_the_stroke() {
    let stroke_count = |h: &Headless, id: u32| -> usize {
        develop(h)
            .masks
            .iter()
            .find(|m| m.id == id)
            .map(|m| m.components.iter().map(|c| if let MaskShape::Brush { strokes } = &c.shape { strokes.len() } else { 0 }).sum())
            .unwrap_or(0)
    };
    for pick in ["mask", "photo", "next", "undo", "new"] {
        let mut h = detail("panel.masking");
        h.settle(SETTLE);
        exec(&mut h, "tool.brush", json!({"new": true}));
        h.app.ui.brush_auto_mask = false;
        brush_at(&mut h, 0.2, 0.5);
        exec(&mut h, "mask.adjust", json!({"values": {"exposure": 1.0}}));
        let first = h.app.session.active_mask.expect("the first mask");
        exec(&mut h, "tool.brush", json!({"new": true}));
        brush_at(&mut h, 0.6, 0.5);
        exec(&mut h, "mask.adjust", json!({"values": {"exposure": -1.0}}));
        let second = h.app.session.active_mask.expect("the second mask");
        assert_ne!(first, second);
        let second_before = develop(&h).masks.iter().find(|m| m.id == second).cloned();
        // a live stroke on the second mask (it has settings: its effect shows while painting)
        pointer(&mut h, json!([{"kind": "down", "x": 0.6, "y": 0.7}, {"kind": "drag", "x": 0.65, "y": 0.7}, {"kind": "drag", "x": 0.7, "y": 0.7}]));
        h.step();
        assert!(matches!(h.app.gesture, Some(crate::panels::detail::Gesture::Brush { live: Some(_), .. })), "{pick}: a live stroke");
        let photo = h.app.session.active().expect("a photo");
        let (first_strokes, masks) = (stroke_count(&h, first), develop(&h).masks.len());
        match pick {
            "mask" => {
                exec(&mut h, "mask.select", json!({"id": first}));
            }
            "photo" => {
                let other = h.app.session.visible_cloned().into_iter().find(|p| *p != photo).expect("another photo");
                exec(&mut h, "library.select", json!({"ids": [other.0]}));
            }
            "next" => {
                exec(&mut h, "library.next", json!({}));
                assert_ne!(h.app.session.active(), Some(photo), "stepped to the next photo");
            }
            "undo" => {
                exec(&mut h, "edit.undo", json!({}));
            }
            _ => {
                exec(&mut h, "tool.brush", json!({"new": true}));
            }
        }
        let (third, second_now) = (h.app.session.active_mask, stroke_count(&h, second));
        assert!(h.app.gesture.is_none(), "{pick}: the stroke ended");
        assert!(h.app.session.interaction.is_none(), "{pick}: its undo step closed");
        // the pointer carries on and lets go: nothing lands on what was picked
        pointer(&mut h, json!([{"kind": "drag", "x": 0.75, "y": 0.7}, {"kind": "drag", "x": 0.8, "y": 0.7}, {"kind": "up", "x": 0.8, "y": 0.7}]));
        h.step();
        h.step();
        match pick {
            "mask" => {
                assert_eq!(stroke_count(&h, first), first_strokes, "the picked mask's strokes are untouched");
                assert_eq!(develop(&h).masks.len(), masks, "no new mask");
            }
            "undo" => {
                let second_after = develop(&h).masks.iter().find(|m| m.id == second).cloned();
                assert_eq!(second_after, second_before, "the stroke before the undone one is kept as it was");
            }
            "new" => {
                assert_ne!(third, Some(second), "a new mask");
                assert_eq!(stroke_count(&h, second), second_now, "what was painted stays on its mask, nothing more");
                assert_eq!(third.map_or(0, |m| stroke_count(&h, m)), 0, "nothing of the old stroke lands on the new mask");
            }
            _ => assert!(develop(&h).masks.is_empty(), "{pick}: no mask started on the new photo: {:?}", develop(&h).masks.len()),
        }
        // and the next press paints again (the brush armed again: picking a mask or photo puts it down)
        exec(&mut h, "tool.brush", json!({}));
        h.step();
        pointer(&mut h, json!([{"kind": "down", "x": 0.3, "y": 0.3}, {"kind": "drag", "x": 0.35, "y": 0.3}, {"kind": "up", "x": 0.35, "y": 0.3}]));
        h.step();
        assert!(!develop(&h).masks.is_empty(), "{pick}: a new press paints");
        h.settle(SETTLE);
    }
}

/// Lens Blur Brush Refinement: Focus / Blur pick a brush that paints on the photo from the Edit
/// panel (one `lensBlur.brushStroke` per drag, with the brush's settings); ⌥ erases; Reset clears.
#[test]
fn lens_blur_focus_and_blur_brushes_paint_on_the_photo() {
    // (`panel.edit` toggles the panel, which a session opens on: set it instead)
    let mut h = detail("panel.masking");
    // tall enough for the Lens Blur section under the closed sections
    assert_eq!(h.request("ui.resize", json!({"width": 1200, "height": 1400}), T)["ok"], true);
    let r = h.request("ui.set", json!({"right": "edit", "openSections": ["lensBlur"], "histogram": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    // off: the brushes don't paint
    click(&mut h, "button:lensBlurFocus");
    assert_eq!(h.app.ui.tool, "", "no brush while the blur is off");
    click(&mut h, "check:lensBlur.enabled");
    assert!(develop(&h).lens_blur.enabled);
    click(&mut h, "button:lensBlurFocus");
    assert_eq!(h.app.ui.tool, "lensBlurFocus");
    h.app.ui.lens_blur_brush_amount = 60.0;
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.3, "y": 0.5}, {"kind": "drag", "x": 0.4, "y": 0.5}, {"kind": "drag", "x": 0.5, "y": 0.5}, {"kind": "up", "x": 0.5, "y": 0.5}]),
    );
    let b = develop(&h).lens_blur;
    assert_eq!(b.focus_strokes.len(), 1, "{b:?}");
    assert!(b.focus_strokes[0].points.len() >= 2 && b.focus_strokes[0].density == 60.0 && b.blur_strokes.is_empty());
    assert!((b.focus_strokes[0].size - h.app.ui.brush_size as f64).abs() < 1e-6, "the shared brush's size");
    click(&mut h, "button:lensBlurBlur");
    assert_eq!(h.app.ui.tool, "lensBlurBlur");
    brush_at(&mut h, 0.6, 0.4);
    let r = h.request("ui.pointer", json!({"events": [{"kind": "down", "x": 0.7, "y": 0.4}, {"kind": "up", "x": 0.7, "y": 0.4}], "alt": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    let b = develop(&h).lens_blur;
    assert_eq!(b.blur_strokes.len(), 2);
    assert!(!b.blur_strokes[0].erase && b.blur_strokes[1].erase, "⌥ erases");
    click(&mut h, "button:lensBlurBrushReset");
    let b = develop(&h).lens_blur;
    assert!(b.focus_strokes.is_empty() && b.blur_strokes.is_empty());
    // switching the blur off puts the brush down
    click(&mut h, "check:lensBlur.enabled");
    assert_eq!(h.app.ui.tool, "");
    h.settle(SETTLE);
}

/// Lens Blur focus shape: without a focus mask a button per shape sets it; with one they're gone.
#[test]
fn lens_blur_shape_buttons_pick_the_focus_shape() {
    use lightcraft_develop::FocusShape;
    let mut h = detail("panel.masking");
    assert_eq!(h.request("ui.resize", json!({"width": 1200, "height": 1400}), T)["ok"], true);
    let r = h.request("ui.set", json!({"right": "edit", "openSections": ["lensBlur"], "histogram": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    click(&mut h, "check:lensBlur.enabled");
    assert_eq!(develop(&h).lens_blur.shape, FocusShape::Auto);
    click(&mut h, "lensBlurShape:wide");
    assert_eq!(develop(&h).lens_blur.shape, FocusShape::Wide);
    click(&mut h, "lensBlurShape:tall");
    assert_eq!(develop(&h).lens_blur.shape, FocusShape::Tall);
    click(&mut h, "lensBlurShape:auto");
    assert_eq!(develop(&h).lens_blur.shape, FocusShape::Auto);
    // a focus mask: the shape is the mask's, no buttons
    exec(&mut h, "mask.add", json!({"kind": "radial"}));
    let id = develop(&h).masks[0].id;
    exec(&mut h, "develop.merge", json!({"settings": {"lens_blur": {"focus_mask": id}}}));
    let r = h.request("ui.set", json!({"right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.clickWidget", json!({"id": "lensBlurShape:round"}), T);
    assert_eq!(r["ok"], false, "no shape buttons with a focus mask: {r}");
    h.settle(SETTLE);
}

/// While Apply is off the focus controls don't respond; on, Move & Resize drags the fixed shape on
/// the photo (one undo step per drag) and a shape button puts it back in the middle.
#[test]
fn lens_blur_focus_controls_follow_apply_and_the_shape_moves() {
    use lightcraft_develop::FocusShape;
    let mut h = detail("panel.masking");
    assert_eq!(h.request("ui.resize", json!({"width": 1200, "height": 1400}), T)["ok"], true);
    let r = h.request("ui.set", json!({"right": "edit", "openSections": ["lensBlur"], "histogram": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    // off: shape buttons, Find Subject and In Focus are inert
    let before = develop(&h).lens_blur;
    click(&mut h, "lensBlurShape:wide");
    click(&mut h, "button:lensBlurFindSubject");
    click(&mut h, "dropdown:lensBlurFocus");
    let r = h.request("ui.clickWidget", json!({"id": "lensBlurFocus:subject"}), T);
    assert_eq!(r["ok"], false, "the In Focus menu doesn't open: {r}");
    assert_eq!(develop(&h).lens_blur, before, "nothing changes while Apply is off");
    // on: a round shape, then Move & Resize
    click(&mut h, "check:lensBlur.enabled");
    click(&mut h, "lensBlurShape:round");
    assert_eq!(develop(&h).lens_blur.shape, FocusShape::Round);
    click(&mut h, "button:lensBlurEditShape");
    assert_eq!(h.app.ui.tool, "lensBlurShape");
    // drag the middle of the photo (the shape's centre) to the right
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.5, "y": 0.5}, {"kind": "drag", "x": 0.55, "y": 0.5}, {"kind": "drag", "x": 0.6, "y": 0.5}, {"kind": "up", "x": 0.6, "y": 0.5}]),
    );
    let a = develop(&h).lens_blur.area.expect("moved");
    assert!(a.center.x > 0.57 && (a.center.y - 0.5).abs() < 0.02, "{a:?}");
    assert!((a.rx - 0.22).abs() < 1e-9 && (a.ry - 0.22).abs() < 1e-9, "same size");
    // one drag, one undo step
    exec(&mut h, "edit.undo", json!({}));
    assert!(develop(&h).lens_blur.area.is_none(), "{:?}", develop(&h).lens_blur.area);
    exec(&mut h, "edit.redo", json!({}));
    assert!(develop(&h).lens_blur.area.is_some());
    // the preset button puts it back in the middle
    click(&mut h, "lensBlurShape:round");
    assert!(develop(&h).lens_blur.area.is_none());
    // switching the blur off puts the tool down
    click(&mut h, "check:lensBlur.enabled");
    assert_eq!(h.app.ui.tool, "");
    h.settle(SETTLE);
}

/// A mask's Lens Blur is a block of its own under the mask's sliders: which side it blurs, its
/// sliders, an eye that switches it off (its controls then inert) and a header that folds it.
#[test]
fn a_masks_lens_blur_block_picks_the_side_and_switches_off() {
    let mut h = detail("panel.masking");
    assert_eq!(h.request("ui.resize", json!({"width": 1200, "height": 3200}), T)["ok"], true);
    exec(&mut h, "mask.add", json!({"kind": "linear", "start": [0.5, 0.2], "end": [0.5, 0.7]}));
    h.settle(SETTLE);
    let adjust = |h: &Headless| develop(h).masks[0].adjust;
    // the block's own sliders, not one more in the list
    assert!(h.app.widgets.iter().any(|(id, _)| id == "section:maskLensBlur"));
    assert!(h.app.widgets.iter().any(|(id, _)| id == "slider:lens_blur_transition"));
    // blurring the outside starts with a visible amount
    click(&mut h, "button:maskLensBlurSide-outside");
    let a = adjust(&h);
    assert!(a.lens_blur_outside && a.lens_blur == 50.0, "{a:?}");
    let r = h.request("ui.clickWidget", json!({"id": "slider:lens_blur_boost", "fx": 0.6}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(adjust(&h).lens_blur_boost > 30.0, "{:?}", adjust(&h));
    // the eye (shown over the header) switches it off and keeps the values
    h.request("ui.hoverWidget", json!({"id": "section:maskLensBlur"}), T);
    h.settle(SETTLE);
    click(&mut h, "sectionEye:maskLensBlur");
    let off = adjust(&h);
    assert!(off.lens_blur_off && off.lens_blur == 50.0 && off.lens_blur_outside, "{off:?}");
    // off: its controls don't respond
    click(&mut h, "button:maskLensBlurSide-inside");
    assert_eq!(adjust(&h), off);
    // on again
    click(&mut h, "sectionEye:maskLensBlur");
    assert!(!adjust(&h).lens_blur_off);
    // the header folds it
    click(&mut h, "section:maskLensBlur");
    assert!(h.app.ui.section_folded("maskLensBlur"));
    click(&mut h, "section:maskLensBlur");
    assert!(!h.app.ui.section_folded("maskLensBlur"));
    h.settle(SETTLE);
}

#[test]
fn legacy_subject_says_so_once_per_session() {
    let mut h = detail("panel.masking");
    if h.app.session.segmenter.remote_endpoint().is_some() || !lightcraft_engine::segment::Segmenter::AVAILABLE {
        lightcraft_testkit::skip!(Feature, "Subject only falls back with a notice in a SAM build with no remote worker");
        return;
    }
    h.app.session.segmenter.dir = Some(std::env::temp_dir().join(format!("lc-subject-notice-{}", std::process::id())));
    let toast = |h: &Headless| h.app.ui.toast.as_ref().map(|t| t.0.clone());
    h.app.ui.toast = None;
    exec(&mut h, "mask.add", json!({"kind": "subject"}));
    assert!(toast(&h).is_some_and(|t| t.contains("Subject") && t.contains("SAM 3")), "{:?}", toast(&h));
    assert_eq!(develop(&h).masks[0].components[0].shape, MaskShape::Subject);
    h.app.ui.toast = None;
    // a ui.set (a script, the control channel) doesn't make the session forget it said so
    let r = h.request("ui.set", json!({"brushSize": 0.05}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, "mask.add", json!({"kind": "background"}));
    assert_eq!(toast(&h), None, "said once per session");
    assert_eq!(develop(&h).masks[1].components[0].shape, MaskShape::Background);
}

#[test]
fn a_sam_subject_reads_subject_and_inverted_background() {
    use lightcraft_develop::{MaskComponent, MaskOp};
    let c = |invert| MaskComponent {
        name: None,
        op: MaskOp::Add,
        invert,
        shape: MaskShape::Prompt { text: lightcraft_engine::segment::SUBJECT_PROMPT.into(), seg: None, detail: vec![], edge: 0.0 },
    };
    assert_eq!(crate::panels::masking::component_label(&c(false)), "Subject");
    assert_eq!(crate::panels::masking::component_label(&c(true)), "Background");
}

#[test]
fn a_sam_subject_and_background_keep_their_own_icons() {
    use crate::icons::Icon;
    use crate::panels::masking::component_icon;
    use lightcraft_develop::{MaskComponent, MaskOp};
    let c = |text: &str, invert| MaskComponent {
        name: None,
        op: MaskOp::Add,
        invert,
        shape: MaskShape::Prompt { text: text.into(), seg: None, detail: vec![], edge: 0.0 },
    };
    let subject = lightcraft_engine::segment::SUBJECT_PROMPT;
    assert_eq!(component_icon(&c(subject, false)), Icon::Subject);
    assert_eq!(component_icon(&c(subject, true)), Icon::Background);
    assert_eq!(component_icon(&c("red car", false)), Icon::Describe);
}

/// Review of #3988: a drag whose press, move and release arrive in one host frame still draws the gradient, from the
/// press to the release. (The framework hands the press to one frame and the move and release to the next.)
#[test]
fn a_gradient_drag_within_one_host_frame_draws_it() {
    let mut h = detail("panel.masking");
    click(&mut h, "maskNew:linear");
    let img = h.app.image_rect.unwrap();
    let at = |x: f32, y: f32| egui::pos2(img.left() + x * img.width(), img.top() + y * img.height());
    let (a, b) = (at(0.3, 0.3), at(0.7, 0.7));
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    h.events.extend([egui::Event::PointerMoved(a), button(a, true), egui::Event::PointerMoved(b), button(b, false)]);
    h.step();
    h.step();
    let d = develop(&h);
    assert_eq!(d.masks.len(), 1, "the drag drew a gradient");
    let MaskShape::Linear { start, end } = d.masks[0].components[0].shape.clone() else { panic!("linear") };
    assert!(start.x < end.x && start.y < end.y, "from the press towards the release: {start:?} {end:?}");
    assert!((end.x - 0.7).abs() < 0.02 && (end.y - 0.7).abs() < 0.02, "it ends at the release: {end:?}");
}

/// Review of #3988: a gradient drawn over several frames, whose last frame moves the pointer on and releases it
/// there, ends where the button is let go, not where the drag's previous frame left it. Linear and radial both.
#[test]
fn a_drawn_gradient_ends_at_the_release_when_the_last_frame_moves() {
    let mut h = detail("panel.masking");
    let img = h.app.image_rect.unwrap();
    let at = |x: f32, y: f32| egui::pos2(img.left() + x * img.width(), img.top() + y * img.height());
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    let (rel, prev) = ((0.75, 0.65), (0.45, 0.4));
    for (i, kind) in ["linear", "radial"].into_iter().enumerate() {
        click(&mut h, &format!("maskNew:{kind}"));
        h.events.extend([egui::Event::PointerMoved(at(0.3, 0.3)), button(at(0.3, 0.3), true)]);
        h.step();
        h.events.push(egui::Event::PointerMoved(at(0.4, 0.35)));
        h.step();
        h.events.push(egui::Event::PointerMoved(at(prev.0, prev.1)));
        h.step();
        // the last frame moves on and lets go
        h.events.extend([egui::Event::PointerMoved(at(rel.0, rel.1)), button(at(rel.0, rel.1), false)]);
        h.step();
        h.step();
        let d = develop(&h);
        assert_eq!(d.masks.len(), i + 1, "the drag drew a {kind} gradient");
        let reach = match d.masks[i].components[0].shape.clone() {
            MaskShape::Linear { end, .. } => (end.x, end.y),
            MaskShape::Radial { center, rx, ry, .. } => {
                // the corner of its box the drag reached; the radii are in long-edge units
                let long = img.width().max(img.height()) as f64;
                (center.x + rx * long / img.width() as f64, center.y + ry * long / img.height() as f64)
            }
            other => panic!("{other:?}"),
        };
        let dist = |p: (f32, f32)| (reach.0 - f64::from(p.0)).hypot(reach.1 - f64::from(p.1));
        assert!(dist(rel) < dist(prev), "{kind} reaches the release {rel:?}, not the last drag frame {prev:?}: {reach:?}");
        assert!(h.app.gesture.is_none() && h.app.ui.tool.is_empty(), "the drawing ended");
    }
}

/// Review of #3988: the frame of a release moves an existing mask's handle too. A linear gradient's end and a
/// radial one's pin, dragged over several frames whose last moves the pointer on and lets go there, end at the
/// release, not where the previous frame left them.
#[test]
fn a_dragged_mask_handle_ends_at_the_release_when_the_last_frame_moves() {
    let mut h = detail("panel.masking");
    let img = h.app.image_rect.unwrap();
    let at = |x: f32, y: f32| egui::pos2(img.left() + x * img.width(), img.top() + y * img.height());
    let norm = |p: egui::Pos2| (f64::from((p.x - img.left()) / img.width()), f64::from((p.y - img.top()) / img.height()));
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    exec(&mut h, "mask.add", json!({"kind": "linear", "start": [0.5, 0.2], "end": [0.5, 0.6]}));
    h.step();
    let lin = h.app.session.active_mask.expect("the linear mask");
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.3, 0.7], "rx": 0.1, "ry": 0.08}));
    h.step();
    let rad = h.app.session.active_mask.expect("the radial mask");
    let reach = |h: &Headless, mid: u32| match develop(h).masks.iter().find(|m| m.id == mid).map(|m| m.components[0].shape.clone()) {
        Some(MaskShape::Linear { end, .. }) => (end.x, end.y),
        Some(MaskShape::Radial { center, .. }) => (center.x, center.y),
        other => panic!("{other:?}"),
    };
    for (mid, grip, rel, prev) in
        [(lin, format!("maskHandle:{lin}:0:1"), (0.8, 0.75), (0.6, 0.65)), (rad, format!("maskPin:{rad}:0"), (0.7, 0.3), (0.45, 0.5))]
    {
        // (a click selects the mask whose grip it is first, so the grip is the one on top)
        exec(&mut h, "mask.select", json!({"id": mid}));
        h.step();
        let from = h.app.widgets.iter().find(|(w, _)| w == &grip).map(|(_, r)| r.center()).unwrap_or_else(|| panic!("{grip} is on the pane"));
        let start = reach(&h, mid);
        h.events.extend([egui::Event::PointerMoved(from), button(from, true)]);
        h.step();
        h.events.push(egui::Event::PointerMoved(from + egui::vec2(8.0, 8.0)));
        h.step();
        h.events.push(egui::Event::PointerMoved(at(prev.0, prev.1)));
        h.step();
        // the last frame moves on and lets go
        h.events.extend([egui::Event::PointerMoved(at(rel.0, rel.1)), button(at(rel.0, rel.1), false)]);
        h.step();
        h.step();
        let got = reach(&h, mid);
        // the handle moved by the pointer's whole path, press to release
        let (p0, p1) = (norm(from), (f64::from(rel.0), f64::from(rel.1)));
        let want = (start.0 + p1.0 - p0.0, start.1 + p1.1 - p0.1);
        assert!((got.0 - want.0).abs() < 0.01 && (got.1 - want.1).abs() < 0.01, "{grip} ends at the release: {got:?}, want {want:?}");
        assert!(h.app.gesture.is_none(), "the drag ended");
    }
}

/// Review of #3988: with a gradient picked, a press the photo did not take (here on the panel beside it) that is
/// dragged onto the photo and let go there draws nothing.
#[test]
fn a_press_off_the_photo_released_on_it_draws_no_gradient() {
    let mut h = detail("panel.masking");
    click(&mut h, "maskNew:linear");
    let img = h.app.image_rect.unwrap();
    let canvas = h.app.canvas_rect.unwrap();
    let off = egui::pos2(canvas.right() + 40.0, canvas.bottom() - 40.0);
    assert!(!img.contains(off), "{off:?} is off the photo {img:?}");
    let on = egui::pos2(img.left() + 0.6 * img.width(), img.top() + 0.6 * img.height());
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    h.events.extend([egui::Event::PointerMoved(off), button(off, true), egui::Event::PointerMoved(on), button(on, false)]);
    h.step();
    h.step();
    h.step();
    assert!(develop(&h).masks.is_empty(), "nothing was drawn");
}

/// Review of #3988: a gradient picked with the pointer and then left for another new mask (Luminance, from the same
/// grid) is put down: a drag on the photo afterwards draws no gradient. The same holds for a component placed from
/// Add ▸ Luminance Range after Add ▸ Linear Gradient was picked.
#[test]
fn another_new_mask_puts_down_a_picked_gradient() {
    let mut h = detail("panel.masking");
    click(&mut h, "maskNew:linear");
    assert_eq!(h.app.ui.tool, "draw:linear");
    click(&mut h, "maskNew:luminanceRange");
    assert_eq!(develop(&h).masks.len(), 1, "the Luminance mask");
    assert!(crate::panels::detail::gradient_tool(&h.app.ui.tool).is_none(), "the gradient is put down: {}", h.app.ui.tool);
    pointer(&mut h, json!([{"kind": "down", "x": 0.3, "y": 0.3}, {"kind": "drag", "x": 0.5, "y": 0.5}, {"kind": "up", "x": 0.5, "y": 0.5}]));
    let d = develop(&h);
    assert_eq!((d.masks.len(), d.masks[0].components.len()), (1, 1), "the drag drew no gradient");

    click(&mut h, "button:maskAddComp");
    click(&mut h, "maskComp:add:linear");
    assert_eq!(h.app.ui.tool, "draw:linear:add");
    click(&mut h, "button:maskAddComp");
    click(&mut h, "maskComp:add:luminanceRange");
    assert!(crate::panels::detail::gradient_tool(&h.app.ui.tool).is_none(), "put down: {}", h.app.ui.tool);
    let before = develop(&h).masks[0].components.len();
    pointer(&mut h, json!([{"kind": "down", "x": 0.3, "y": 0.3}, {"kind": "drag", "x": 0.5, "y": 0.5}, {"kind": "up", "x": 0.5, "y": 0.5}]));
    assert_eq!(develop(&h).masks[0].components.len(), before, "the drag drew no gradient component");
}

/// Side by side, a drag on the Before pane draws no gradient: nothing on that pane is the mask's, as a press there
/// grabs no handle either. The same drag on the After pane draws one.
#[test]
fn a_drag_on_the_before_pane_draws_no_gradient() {
    let mut h = detail("panel.masking");
    h.app.ui.before_after = crate::state::BeforeAfter::SideBySide;
    h.settle(SETTLE);
    let (img, canvas) = (h.app.image_rect.expect("the After view"), h.app.canvas_rect.expect("the canvas"));
    // the Before view mirrors the After one about the canvas centre at Fit
    let shift = egui::vec2(img.left() + img.right() - 2.0 * canvas.center().x, 0.0);
    assert!(shift.x > 100.0, "two panes, {shift:?} apart");
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    let drag = |h: &mut Headless, a: egui::Pos2, b: egui::Pos2| {
        click(h, "maskNew:linear");
        h.events.extend([egui::Event::PointerMoved(a), button(a, true)]);
        h.step();
        h.events.push(egui::Event::PointerMoved(a.lerp(b, 0.5)));
        h.step();
        h.events.push(egui::Event::PointerMoved(b));
        h.step();
        h.events.push(button(b, false));
        h.step();
        h.step();
        develop(h).masks.len()
    };
    let at = |x: f32, y: f32| img.min + egui::vec2(x * img.width(), y * img.height());
    let (a, b) = (at(0.3, 0.3), at(0.6, 0.6));
    assert_eq!(drag(&mut h, a - shift, b - shift), 0, "the Before pane draws nothing");
    exec(&mut h, "tool.none", json!({}));
    assert_eq!(drag(&mut h, a, b), 1, "the After pane draws the gradient");
}

/// A gradient picked for drawing while a Brush stroke is still held (its key mid-stroke) draws nothing with that
/// press: the stroke's drag goes on and is let go without a gradient, and the next drag on the photo draws one.
#[test]
fn a_gradient_picked_mid_stroke_waits_for_the_next_press() {
    let mut h = detail("panel.masking");
    h.settle(SETTLE);
    exec(&mut h, "tool.brush", json!({"new": true}));
    h.app.ui.brush_auto_mask = false;
    pointer(&mut h, json!([{"kind": "down", "x": 0.2, "y": 0.7}, {"kind": "drag", "x": 0.25, "y": 0.7}]));
    let masks = develop(&h).masks.len();
    exec(&mut h, "tool.linear", json!({"draw": true}));
    assert_eq!(h.app.ui.tool, "draw:linear");
    pointer(&mut h, json!([{"kind": "drag", "x": 0.4, "y": 0.6}, {"kind": "drag", "x": 0.6, "y": 0.5}, {"kind": "up", "x": 0.6, "y": 0.5}]));
    assert_eq!(develop(&h).masks.len(), masks, "the held press drew no gradient");
    assert_eq!(h.app.ui.tool, "draw:linear", "the gradient is still picked");
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.3, "y": 0.3}, {"kind": "drag", "x": 0.4, "y": 0.4}, {"kind": "drag", "x": 0.5, "y": 0.5}, {"kind": "up", "x": 0.5, "y": 0.5}]),
    );
    assert_eq!(develop(&h).masks.len(), masks + 1, "the next drag draws it");
    h.settle(SETTLE);
}

/// A gradient picked to draw a component (`op`) with no mask selected is refused at once, as `mask.addComponent`
/// is, not after a whole drag on the photo.
#[test]
fn a_component_gradient_needs_a_selected_mask() {
    let mut h = detail("panel.masking");
    assert!(h.app.session.active_mask.is_none());
    for kind in ["linear", "radial"] {
        let r = h.request("engine.execute", json!({"command": format!("tool.{kind}"), "params": {"draw": true, "op": "add"}}), T);
        assert_eq!(r["ok"], false, "{r}");
        assert!(h.app.ui.tool.is_empty(), "nothing picked: {}", h.app.ui.tool);
    }
    pointer(&mut h, json!([{"kind": "down", "x": 0.3, "y": 0.3}, {"kind": "drag", "x": 0.5, "y": 0.5}, {"kind": "up", "x": 0.5, "y": 0.5}]));
    assert!(develop(&h).masks.is_empty());
}

/// A gradient picked from one mask's + / − menu goes into that mask: selecting another mask before the drag puts the
/// tool down, and the drag then adds nothing to either. Selecting the same mask again keeps it.
#[test]
fn a_component_gradient_is_put_down_when_another_mask_is_selected() {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "luminanceRange"}));
    let first = h.app.session.active_mask.expect("a selected mask");
    exec(&mut h, "mask.add", json!({"kind": "luminanceRange"}));
    let second = h.app.session.active_mask.expect("a selected mask");
    exec(&mut h, "mask.select", json!({"id": first}));
    exec(&mut h, "tool.linear", json!({"draw": true, "op": "subtract"}));
    exec(&mut h, "mask.select", json!({"id": first}));
    assert_eq!(h.app.ui.tool, "draw:linear:subtract", "the same mask keeps it");
    exec(&mut h, "mask.select", json!({"id": second}));
    assert!(h.app.ui.tool.is_empty(), "another mask puts it down: {}", h.app.ui.tool);
    pointer(&mut h, json!([{"kind": "down", "x": 0.3, "y": 0.3}, {"kind": "drag", "x": 0.5, "y": 0.5}, {"kind": "up", "x": 0.5, "y": 0.5}]));
    let d = develop(&h);
    assert!(d.masks.iter().all(|m| m.components.len() == 1), "no component drawn: {:?}", d.masks);
    // a new mask's gradient doesn't belong to one: it stays picked
    exec(&mut h, "tool.radial", json!({"draw": true}));
    exec(&mut h, "mask.select", json!({"id": first}));
    assert_eq!(h.app.ui.tool, "draw:radial");
}

/// A gradient picked for drawing while a mask's handle is being dragged (by automation: the pointer is busy) ends
/// that drag where it is, as one undo step of its own, before the next drag draws the gradient as another.
#[test]
fn a_gradient_picked_mid_handle_drag_ends_the_drag_first() {
    let mut h = detail("panel.masking");
    h.settle(SETTLE);
    exec(&mut h, "mask.add", json!({"kind": "linear", "start": [0.5, 0.2], "end": [0.5, 0.7]}));
    h.step();
    let shape = |h: &Headless| develop(h).masks[0].components[0].shape.clone();
    let before = shape(&h);
    // (anywhere on the photo drags the selected linear gradient)
    pointer(&mut h, json!([{"kind": "down", "x": 0.3, "y": 0.5}, {"kind": "drag", "x": 0.35, "y": 0.5}, {"kind": "drag", "x": 0.4, "y": 0.5}]));
    assert!(matches!(h.app.gesture, Some(crate::panels::detail::Gesture::MaskHandle { .. })), "a handle drag is held");
    let moved = shape(&h);
    assert_ne!(moved, before, "the drag moved it");
    exec(&mut h, "tool.linear", json!({"draw": true}));
    h.step();
    pointer(&mut h, json!([{"kind": "up", "x": 0.4, "y": 0.5}]));
    // (its release is the gradient tool's now: a handle drag left held would move the mask again on a later drag)
    assert!(h.app.gesture.is_none(), "the handle drag ended: {:?}", h.app.gesture.is_some());
    assert_eq!(shape(&h), moved, "where it was");
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.2, "y": 0.2}, {"kind": "drag", "x": 0.3, "y": 0.3}, {"kind": "drag", "x": 0.4, "y": 0.4}, {"kind": "up", "x": 0.4, "y": 0.4}]),
    );
    assert_eq!(develop(&h).masks.len(), 2, "the next drag draws the gradient");
    exec(&mut h, "edit.undo", json!({}));
    assert_eq!(develop(&h).masks.len(), 1, "one undo removes the drawn gradient");
    assert_eq!(shape(&h), moved, "and keeps the handle drag");
    exec(&mut h, "edit.undo", json!({}));
    assert_eq!(shape(&h), before, "the next undoes the handle drag");
    h.settle(SETTLE);
}

/// A gradient asked for with a bad `op` while a Brush stroke is held is refused before anything changes: the stroke
/// goes on.
#[test]
fn a_refused_gradient_leaves_a_held_brush_stroke_alone() {
    let mut h = detail("panel.masking");
    h.settle(SETTLE);
    exec(&mut h, "tool.brush", json!({"new": true}));
    h.app.ui.brush_auto_mask = false;
    pointer(&mut h, json!([{"kind": "down", "x": 0.2, "y": 0.7}, {"kind": "drag", "x": 0.25, "y": 0.7}]));
    assert!(matches!(h.app.gesture, Some(crate::panels::detail::Gesture::Brush { .. })), "a stroke is held");
    let r = h.request("engine.execute", json!({"command": "tool.radial", "params": {"draw": true, "op": "xor"}}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert!(matches!(h.app.gesture, Some(crate::panels::detail::Gesture::Brush { .. })), "the stroke goes on");
    assert_eq!(h.app.ui.tool, "brush");
    pointer(&mut h, json!([{"kind": "up", "x": 0.25, "y": 0.7}]));
    h.settle(SETTLE);
}

/// A press held on the Linear tile or a menu's Linear Gradient row, longer than egui's own click allows, is still a
/// pointer pick: the framework runs the control on its release, and the gradient waits for a drag instead of being
/// placed at once as a keyboard pick is.
#[test]
fn a_slow_pointer_pick_still_waits_for_a_drag() {
    let held_click = |h: &mut Headless, id: &str| {
        h.step();
        let at = h.app.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| r.center()).expect(id);
        let press = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        h.events.push(egui::Event::PointerMoved(at));
        h.step();
        h.events.push(press(true));
        // a second and a half
        for _ in 0..90 {
            h.step();
        }
        h.events.push(press(false));
        h.step();
        h.step();
    };
    let mut h = detail("panel.masking");
    held_click(&mut h, "maskNew:linear");
    assert_eq!(h.app.ui.tool, "draw:linear", "the tile picks the tool");
    assert!(develop(&h).masks.is_empty(), "and places nothing");

    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "luminanceRange"}));
    click(&mut h, "button:maskAddComp");
    held_click(&mut h, "maskComp:add:linear");
    assert_eq!(h.app.ui.tool, "draw:linear:add", "the menu row picks the tool");
    assert_eq!(develop(&h).masks[0].components.len(), 1, "and adds nothing yet");
}

/// A press held still on the photo, longer than egui's own click allows, and let go where it began draws no gradient,
/// keeps the tool and says how to draw one, as a quick click does.
#[test]
fn a_slow_tap_on_the_photo_says_how_to_draw_the_gradient() {
    let mut h = detail("panel.masking");
    let hint = crate::i18n::tr("Drag on the photo to draw the gradient · Esc cancels").to_string();
    click(&mut h, "maskNew:linear");
    h.app.ui.toast = None;
    let img = h.app.image_rect.unwrap();
    let at = img.min + egui::vec2(0.4 * img.width(), 0.4 * img.height());
    let press = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    h.events.push(egui::Event::PointerMoved(at));
    h.step();
    h.events.push(press(true));
    // a second and a half
    for _ in 0..90 {
        h.step();
    }
    h.events.push(press(false));
    h.step();
    assert!(develop(&h).masks.is_empty(), "a tap makes no gradient");
    assert_eq!(h.app.ui.tool, "draw:linear", "the tool stays picked");
    assert_eq!(h.app.ui.toast.as_ref().map(|t| t.0.clone()), Some(hint));
}

/// A gradient placed at once with L / R (`tool.linear` / `tool.radial`) leaves no tool on, as one placed from the
/// keyboard on its tile does: the next Esc goes back from the photo instead of putting down a tool that does nothing.
#[test]
fn esc_after_a_placed_gradient_goes_back_at_once() {
    for kind in ["linear", "radial"] {
        let mut h = detail("panel.masking");
        exec(&mut h, &format!("tool.{kind}"), json!({}));
        assert_eq!(develop(&h).masks.len(), 1, "{kind}: placed at once");
        exec(&mut h, "view.back", json!({}));
        assert_ne!(h.app.ui.view, crate::state::ViewMode::Detail, "{kind}: one Esc goes back");
    }
}

// Given a selected mask, the mouse wheel scrolls its settings to the end, so the Lens Blur block's last slider
// comes into view: a measuring pass that saw the slider rows shorter held the scroll above it (#5391)
#[test]
fn the_wheel_scrolls_the_mask_settings_to_the_lens_blur_sliders() {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "linear", "start": [0.5, 0.2], "end": [0.5, 0.7]}));
    h.settle(T);
    assert!(!h.app.ui.section_folded("maskLensBlur"), "the Lens Blur block starts open");
    let panel = h.app.widgets.iter().find(|(w, _)| w == "panel:right_panel").map(|(_, r)| *r).expect("the right panel is laid out");
    h.events.push(egui::Event::PointerMoved(panel.center()));
    h.step();
    for _ in 0..80 {
        h.events.push(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: egui::vec2(0.0, -3.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
    }
    h.settle(T);
    let panel = h.app.widgets.iter().find(|(w, _)| w == "panel:right_panel").map(|(_, r)| *r).expect("the right panel is laid out");
    let last = h.app.widgets.iter().find(|(w, _)| w == "slider:lens_blur_transition").map(|(_, r)| *r).expect("the Transition slider is drawn");
    assert!(panel.contains_rect(last), "the Transition slider {last:?} is out of the right panel {panel:?}");
}

#[test]
fn crop_suggestions_follow_the_remembered_ratio_before_the_first_edit() {
    let mut h = detail("panel.crop");
    h.settle(SETTLE);
    let before = develop(&h);
    h.app.ui.crop_default_aspect = Some(json!([1.0, 1.0]));
    h.step();
    let first = "button:cropSuggestion1";
    assert!(h.step_until(SETTLE, |h| h.app.widgets.iter().any(|(key, _)| key == first)));
    assert_eq!(develop(&h), before);
    let r = h.request("ui.clickWidget", json!({"id":first}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let p = h.app.session.catalog.photo(h.app.session.active().unwrap()).unwrap();
    let edited = develop(&h);
    assert!(edited.crop.aspect.is_some());
    let ratio = edited.crop.geometry.rect_px(f64::from(p.width), f64::from(p.height)).aspect();
    assert!((ratio - 1.0).abs() < 1e-6);
    exec(&mut h, "edit.undo", json!({}));
    assert_eq!(develop(&h), before);
    h.settle(SETTLE);
}

#[test]
fn crop_suggestions_refresh_when_denoising_finishes_without_replacing_the_photo() {
    let mut session = lightcraft_engine::Session::with_demo();
    let id = session.active().unwrap();
    let mut settings = (*session.develop_of(id).unwrap()).clone();
    assert!(lightcraft_develop::controls::set(&mut settings, "enhance.denoise", 60.0));
    session
        .commit("Denoise", lightcraft_catalog::Op::SetDevelop { id, settings: std::sync::Arc::new(settings), label: "Denoise".into(), edited: None })
        .unwrap();
    // Index the edited catalog on the first frame so a later stale-index refresh
    // won't discard the simulated product, which exists only in memory.
    let mut h = detail_with_app(LightcraftApp::new(session, Services { png: None, ..Default::default() }), "panel.crop");
    let first = "button:cropSuggestion1";
    let visible = |h: &Headless| h.app.widgets.iter().any(|(key, _)| key == first);
    assert!(h.step_until(SETTLE, |h| visible(h)));
    let owner = h.app.session.catalog.photo(id).unwrap().clone();
    let before = develop(&h);
    let previous = lightcraft_engine::crop_suggest::target(&h.app.session, &owner);
    h.app
        .session
        .media
        .denoise
        .set(id, lightcraft_engine::media::DenoiseSpec { product: "finished".into(), key: "new correction".into(), make: None });
    let refreshed = lightcraft_engine::crop_suggest::target(&h.app.session, &owner);
    assert_ne!(refreshed, previous, "completing denoise changes the crop inputs");
    h.step();
    assert!(h.step_until(SETTLE, |h| visible(h)));
    assert_eq!(lightcraft_engine::crop_suggest::target(&h.app.session, &owner), refreshed);
    assert!(std::sync::Arc::ptr_eq(&owner, h.app.session.catalog.photo(id).unwrap()));
    assert_eq!(develop(&h), before);
    let r = h.request("ui.clickWidget", json!({"id":first}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(develop(&h).crop.geometry.rect.area() < before.crop.geometry.rect.area(), "the refreshed choice can be applied");
    h.settle(SETTLE);
}

#[test]
fn crop_suggestions_do_not_commit_to_an_auto_sync_selection() {
    let mut h = detail("panel.crop");
    let id = h.app.session.active().unwrap();
    let other = h.app.session.catalog.photos().find(|p| p.id != id).unwrap().id;
    exec(&mut h, "library.select", json!({"ids":[id.0,other.0],"active":id.0}));
    let first = "button:cropSuggestion1";
    assert!(h.step_until(SETTLE, |h| h.app.widgets.iter().any(|(key, _)| key == first)));
    let before = [id, other].map(|p| h.app.session.develop_of(p).unwrap());
    h.app.session.auto_sync = true;
    let r = h.request("ui.clickWidget", json!({"id":first}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(h.app.session.interaction.is_none());
    assert_eq!([id, other].map(|p| h.app.session.develop_of(p).unwrap()), before);
    h.settle(SETTLE);
}

#[test]
fn crop_suggestions_are_accessible_and_only_apply_the_chosen_rectangle() {
    let mut h = detail("panel.crop");
    h.view.ctx.enable_accesskit();
    let before = develop(&h);
    let first = "button:cropSuggestion1";
    assert!(h.step_until(SETTLE, |h| h.app.widgets.iter().any(|(key, _)| key == first)));
    h.step();
    assert_eq!(develop(&h), before);
    let tree = h.view.accesskit.as_ref().unwrap();
    assert!(tree.nodes.iter().any(|(_, node)| node.role() == egui::accesskit::Role::Button && node.label().is_some_and(|s| s.starts_with("Crop 1"))));
    let target = h.app.widget_hits.iter().find(|(key, _)| key == first).unwrap().1.id;
    use craft::ui::runtime::focus::{self, FocusTarget};
    assert!(focus::request(&h.view.ctx, FocusTarget::Id(target)));
    h.step();
    let result = h.request("ui.key", json!({"key":"Enter"}), T);
    assert_eq!(result["ok"], true, "{result}");
    h.step();
    assert!(develop(&h).crop.geometry.rect.area() < before.crop.geometry.rect.area());
    exec(&mut h, "edit.undo", json!({}));
    assert_eq!(develop(&h), before);
    h.settle(SETTLE);
}

fn on_screen(h: &Headless, id: &str) -> usize {
    h.app.widgets.iter().filter(|(w, _)| w == id).count()
}

fn rect_of(h: &Headless, id: &str) -> egui::Rect {
    h.app.widgets.iter().find(|(w, _)| w == id).unwrap_or_else(|| panic!("no widget {id} on screen")).1
}

/// With masks, the tiles wait behind New Mask; choosing one makes its mask and puts them away.
#[test]
fn new_mask_opens_the_tiles_and_choosing_one_adds_a_mask_and_closes_them() {
    let mut h = detail("panel.masking");
    h.step();
    h.step();
    assert_eq!(on_screen(&h, "maskNew:luminanceRange"), 1, "with no masks the tiles show");
    assert_eq!(on_screen(&h, "button:maskNewToggle"), 0, "and there is no New Mask button");
    exec(&mut h, "mask.add", json!({"kind": "luminanceRange"}));
    h.step();
    h.step();
    assert_eq!(on_screen(&h, "maskNew:luminanceRange"), 0, "the tiles are put away once there is a mask");
    assert_eq!(on_screen(&h, "button:maskNewToggle"), 1);
    click(&mut h, "button:maskNewToggle");
    h.step();
    h.step();
    assert_eq!(on_screen(&h, "maskNew:luminanceRange"), 1, "New Mask opens the tiles");
    click(&mut h, "maskNew:luminanceRange");
    h.step();
    h.step();
    assert_eq!(develop(&h).masks.len(), 2, "the tile made a mask");
    assert_eq!(on_screen(&h, "maskNew:luminanceRange"), 0, "and the tiles closed");
}

/// The selected mask's parts sit under its row and above the next mask's row.
#[test]
fn parts_are_laid_out_between_their_masks_row_and_the_next() {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "luminanceRange"}));
    exec(&mut h, "mask.add", json!({"kind": "linear"}));
    exec(&mut h, "mask.select", json!({"id": 1}));
    exec(&mut h, "mask.addComponent", json!({"id": 1, "op": "subtract", "kind": "linear"}));
    h.step();
    h.step();
    let (row, first, second, next) = (rect_of(&h, "mask:1"), rect_of(&h, "component:0"), rect_of(&h, "component:1"), rect_of(&h, "mask:2"));
    assert!(row.bottom() <= first.top(), "{row:?} {first:?}");
    assert!(first.bottom() <= second.top(), "{first:?} {second:?}");
    assert!(second.bottom() <= next.top(), "{second:?} {next:?}");
}

/// Everything the overlay used to show in the panel is in the options its row opens.
#[test]
fn the_overlay_options_hold_every_overlay_control_and_escape_closes_them() {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "linear"}));
    h.step();
    h.step();
    assert_eq!(on_screen(&h, "button:maskOverlay"), 1, "Show Overlay is in the row");
    assert_eq!(on_screen(&h, "button:maskOverlayOptions"), 1);
    let options = ["dropdown:maskOverlayMode", "slider:ui.maskOverlayOpacity", "button:maskOverlayAll", "check:maskPins", "maskOverlayColor:e61e28"];
    for id in options {
        assert_eq!(on_screen(&h, id), 0, "{id} waits in the options");
    }
    click(&mut h, "button:maskOverlayOptions");
    for _ in 0..4 {
        h.step();
    }
    for id in options {
        assert_eq!(on_screen(&h, id), 1, "{id} is reachable in the options");
    }
    let r = h.request("ui.key", json!({"key": "escape"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    for id in options {
        assert_eq!(on_screen(&h, id), 0, "Escape closes the options: {id}");
    }
}

/// Issue #6206: a mask past the number the photo can use looked like any other in the list.
#[test]
fn a_mask_the_photo_cannot_use_is_marked_in_the_list_and_said_when_added() {
    let library = SyntheticLibrary::new("mask-limit");
    let mut app = library.app();
    let photo = app.session.active().unwrap();
    // (a catalog size with room for few masks; the file itself is small)
    app.session
        .catalog
        .apply(lightcraft_catalog::Op::SetContent {
            id: photo,
            width: 16_000,
            height: 9_000,
            file_size: 1,
            content_hash: None,
            preview_only: None,
            preview_checked: String::new(),
        })
        .unwrap();
    let max = app.session.max_masks(photo).unwrap();
    let mut h = detail_with_app(app, "panel.masking");
    h.view.ctx.enable_accesskit();
    let toast = |h: &Headless| h.app.ui.toast.as_ref().map(|t| t.0.clone());
    let why = crate::panels::masking::mask_limit_text(max);
    // the labels of the masks' rows that say its adjustments are not applied, and whether the panel says why
    let marked = |h: &mut Headless| {
        h.app.ui.toast = None;
        h.step();
        h.step();
        let tree = h.view.accesskit.as_ref().unwrap();
        let labels: Vec<String> = tree.nodes.iter().filter_map(|(_, n)| n.label().map(str::to_string)).collect();
        let said = tree.nodes.iter().any(|(_, n)| n.value() == Some(why.as_str()) || n.label() == Some(why.as_str()));
        (labels.into_iter().filter(|l| l.ends_with("(adjustments not applied)")).collect::<Vec<_>>(), said)
    };
    for _ in 0..max {
        exec(&mut h, "mask.add", json!({"kind": "radial"}));
    }
    assert_ne!(toast(&h), Some(why.clone()));
    assert_eq!(marked(&mut h), (vec![], false));

    // one more, by the tile whose own hint must not replace the notice
    click(&mut h, "maskNew:colorRange");
    assert_eq!(toast(&h), Some(why.clone()));
    let extra = develop(&h).masks.last().unwrap().clone();
    assert_eq!(marked(&mut h), (vec![format!("{} (adjustments not applied)", extra.name)], true));

    // a hidden mask is off, not past the limit, and hiding an earlier one makes room
    exec(&mut h, "mask.visible", json!({"id": extra.id}));
    assert_eq!(marked(&mut h), (vec![], false));
    exec(&mut h, "mask.visible", json!({"id": extra.id}));
    assert_eq!(toast(&h), Some(why.clone()));
    assert_eq!(marked(&mut h).0.len(), 1);
    let first = develop(&h).masks[0].id;
    exec(&mut h, "mask.visible", json!({"id": first}));
    assert_eq!(marked(&mut h), (vec![], false));
}

/// `ui.set` rebuilds the UI state; a component name being typed isn't saved, and an unrelated setting leaves it open.
#[test]
fn ui_set_keeps_an_open_component_rename() {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.ui.renaming_component = Some((1, 0, "Sk".into()));
    let r = h.request("ui.set", json!({"filmstrip": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.renaming_component, Some((1, 0, "Sk".into())));
}
