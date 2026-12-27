//! Headless tests of Convert Negative: Photo ▸ Convert Negative switches the conversion on and
//! opens its panel, Simple / Advanced switch the panel, and the Film Base selector samples the
//! photo where it is clicked.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::{RightPanel, ViewMode};
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn negative(h: &Headless) -> lightcraft_develop::Negative {
    let id = h.app.session.active().unwrap();
    h.app.session.develop_of(id).unwrap().negative.clone()
}

#[test]
fn photo_menu_opens_the_panel_and_the_selector_picks_the_film_base() {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let tree = h.request("ui.menu.tree", json!({}), T);
    assert!(tree.to_string().contains("Convert Negative"), "listed in the menus");
    let r = h.request("ui.menu.invoke", json!({"command": "photo.convertNegative"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!((h.app.ui.right, h.app.ui.view), (RightPanel::Negative, ViewMode::Detail));
    let n = negative(&h);
    assert!(n.enabled && !n.advanced && n.measured.is_some(), "{n:?}");
    assert!(!h.app.widgets.iter().any(|(w, _)| w == "icon:negBase"), "Simple has no selector");

    let r = h.request("ui.clickWidget", json!({"id": "button:negativeMode-advanced"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(negative(&h).advanced);
    assert!(negative(&h).base.is_none());

    let r = h.request("ui.clickWidget", json!({"id": "icon:negBase"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.tool, "negBase");
    let img = h.app.image_rect.expect("the photo is on screen");
    let at = img.left_top() + egui::vec2(4.0, img.height() / 2.0);
    h.request("ui.click", json!({"x": at.x, "y": at.y}), T);
    h.settle(SETTLE);
    assert!(negative(&h).base.is_some(), "the click picked the film base");
    assert_eq!(h.app.ui.tool, "", "one pick, then the selector is put away");

    // the panel's Clear button takes the picked base back
    let r = h.request("ui.clickWidget", json!({"id": "button:negative-clearBase"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(negative(&h).base.is_none());

    // the checkbox switches the conversion off, keeping its settings
    let r = h.request("ui.clickWidget", json!({"id": "check:negativeOn"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let n = negative(&h);
    assert!(!n.enabled && n.advanced && n.measured.is_some(), "{n:?}");
}

fn demo() -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    Headless::new(app, [1400.0, 900.0], 1.0)
}

fn click(h: &mut Headless, id: &str) {
    click_unsettled(h, id);
    h.settle(SETTLE);
}

/// A click that does not settle: a toast lasts 6 s of app time and settling moves the clock on by an
/// amount that depends on how long the renders take, so a test reads its toast before it settles.
fn click_unsettled(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
}

/// The text of the toast shown now.
fn toast_text(h: &Headless) -> String {
    h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default()
}

/// The Gray Point selector, as the Film Base one; leaving Advanced or switching the conversion off
/// puts an armed selector away, and switching modes while off leaves it off.
#[test]
fn the_gray_point_selector_and_the_modes() {
    let mut h = demo();
    h.request("ui.menu.invoke", json!({"command": "photo.convertNegative"}), T);
    h.settle(SETTLE);
    click(&mut h, "button:negativeMode-advanced");
    click(&mut h, "icon:negGray");
    assert_eq!(h.app.ui.tool, "negGray");
    let img = h.app.image_rect.expect("the photo is on screen");
    let at = img.center();
    h.request("ui.click", json!({"x": at.x, "y": at.y}), T);
    h.settle(SETTLE);
    let n = negative(&h);
    let gray = n.gray.expect("the click picked a gray point");
    assert!(gray.iter().all(|v| (0.0..=1.0).contains(v)), "{gray:?}");
    assert!(n.base.is_none(), "the film base is left alone");
    assert_eq!(h.app.ui.tool, "");

    // an armed selector goes when its row does
    click(&mut h, "icon:negBase");
    assert_eq!(h.app.ui.tool, "negBase");
    click(&mut h, "button:negativeMode-simple");
    assert_eq!(h.app.ui.tool, "", "Simple has no selector to leave armed");
    assert!(!negative(&h).advanced);

    // switching modes while off leaves the conversion off
    click(&mut h, "check:negativeOn");
    assert!(!negative(&h).enabled);
    click(&mut h, "button:negativeMode-advanced");
    let n = negative(&h);
    assert!(n.advanced && !n.enabled, "{n:?}");
}

/// Done and Return close the panel back to Edit, also while the conversion is off; the Photo menu
/// entry keeps a conversion that is on, and measures one that has no measurement.
#[test]
fn done_return_and_the_menu_entry_again() {
    let mut h = demo();
    h.request("ui.menu.invoke", json!({"command": "photo.convertNegative"}), T);
    h.settle(SETTLE);
    h.request("engine.execute", json!({"command": "develop.negative", "params": {"preset": "Gold 200"}}), T);
    let before = negative(&h);
    let r = h.request("ui.menu.invoke", json!({"command": "photo.convertNegative"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(negative(&h), before, "invoking it again changes nothing");

    h.request("ui.menu.invoke", json!({"command": "tool.done"}), T);
    h.settle(SETTLE);
    assert_eq!(h.app.ui.right, RightPanel::Edit, "Return leaves the panel");

    // a conversion that is on but was never measured (pasted, or saved by an older build)
    let id = h.app.session.active().unwrap();
    let mut d = (*h.app.session.develop_of(id).unwrap()).clone();
    d.negative.measured = None;
    h.app.session.set_develop(id, d, "test").unwrap();
    h.request("ui.menu.invoke", json!({"command": "photo.convertNegative"}), T);
    h.settle(SETTLE);
    assert!(negative(&h).measured.is_some(), "measured on the way in");
    assert_eq!(h.app.ui.right, RightPanel::Negative);

    // off, Done is still there
    click(&mut h, "check:negativeOn");
    click(&mut h, "button:negative-done");
    assert_eq!(h.app.ui.right, RightPanel::Edit);
}

/// A conversion that is on and measured but hidden by its section's eye is shown again by the menu
/// entry, which would otherwise report success and leave the scan negative.
#[test]
fn the_menu_entry_shows_a_hidden_conversion() {
    let mut h = demo();
    h.request("ui.menu.invoke", json!({"command": "photo.convertNegative"}), T);
    h.settle(SETTLE);
    h.request("engine.execute", json!({"command": "develop.sectionEnabled", "params": {"section": "negative", "enabled": false}}), T);
    let id = h.app.session.active().unwrap();
    assert!(!h.app.session.develop_of(id).unwrap().section_enabled("negative"));
    assert!(negative(&h).enabled && negative(&h).measured.is_some());
    let r = h.request("ui.menu.invoke", json!({"command": "photo.convertNegative"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.session.develop_of(id).unwrap().section_enabled("negative"), "the section is shown again");
}

/// On a photo with a lens correction a click on the Film Base selector picks the scan where the
/// corrected view shows it, not where the same normalized point of the unwarped scan is.
#[test]
fn the_selector_picks_through_a_lens_warp() {
    let mut h = demo();
    h.request("ui.menu.invoke", json!({"command": "photo.convertNegative"}), T);
    h.settle(SETTLE);
    h.request("engine.execute", json!({"command": "develop.set", "params": {"control": "optics.distortion", "value": 80}}), T);
    h.settle(SETTLE);
    click(&mut h, "button:negativeMode-advanced");
    click(&mut h, "icon:negBase");
    let img = h.app.image_rect.expect("the photo is on screen");
    let (fx, fy) = (0.04, 0.5);
    let at = img.left_top() + egui::vec2(img.width() * fx, img.height() * fy);
    h.request("ui.click", json!({"x": at.x, "y": at.y}), T);
    h.settle(SETTLE);
    let picked = negative(&h).base.expect("the click picked the film base");
    // the same normalized point of the unwarped scan, which the unfixed mapping sent
    h.request("engine.execute", json!({"command": "develop.negativePick", "params": {"x": fx, "y": fy}}), T);
    let plain = negative(&h).base.expect("a pick");
    assert_ne!(picked, plain, "a point near the edge moves through the warp");
}

#[test]
fn without_a_photo_the_menu_entry_is_an_error() {
    let app = LightcraftApp::new(lightcraft_engine::Session::new(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let r = h.request("ui.menu.invoke", json!({"command": "photo.convertNegative"}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert_ne!(h.app.ui.right, RightPanel::Negative);
}

/// Advanced has a Measure menu (Simple does not): choosing Scene Color stores the choice and
/// measures again, and the menu is named by its label with the choice as its value.
#[test]
fn the_measure_menu_chooses_how_the_measurement_balances_colour() {
    let mut h = demo();
    h.request("ui.menu.invoke", json!({"command": "photo.convertNegative"}), T);
    h.settle(SETTLE);
    assert!(!h.app.widgets.iter().any(|(w, _)| w == "dropdown:negative-balance"), "Simple has no Measure menu");
    click(&mut h, "button:negativeMode-advanced");
    let before = negative(&h);
    assert!(before.measure_neutral);
    click(&mut h, "dropdown:negative-balance");
    click(&mut h, "negative-balance:scene");
    let n = negative(&h);
    assert!(!n.measure_neutral, "{n:?}");
    assert!(n.measured.is_some() && n.measured != before.measured, "the choice measured the scan again");
    click(&mut h, "dropdown:negative-balance");
    click(&mut h, "negative-balance:neutral");
    assert_eq!(negative(&h), before);
}

/// Advanced shows the toning sliders, each named (to a screen reader too) by its visible label; the
/// Border slider measures the scan again once, when the drag ends, as one undo step. Simple has none
/// of them.
#[test]
fn the_advanced_panel_has_the_toning_sliders_and_the_border_measures_again() {
    const SLIDERS: [(&str, &str); 12] = [
        ("negative.border", "Border"),
        ("negative.separation", "Color Separation"),
        ("negative.highlightHue", "Highlight Hue"),
        ("negative.highlightAmount", "Highlight Amount"),
        ("negative.highlightReach", "Highlight Reach"),
        ("negative.shadowHue", "Shadow Hue"),
        ("negative.shadowAmount", "Shadow Amount"),
        ("negative.shadowReach", "Shadow Reach"),
        ("negative.midHue", "Mid-tone Hue"),
        ("negative.midAmount", "Mid-tone Amount"),
        ("negative.highlightRolloff", "Highlight Roll-off"),
        ("negative.shadowRolloff", "Shadow Roll-off"),
    ];
    let mut h = demo();
    h.request("ui.menu.invoke", json!({"command": "photo.convertNegative"}), T);
    h.settle(SETTLE);
    let has = |h: &Headless, id: &str| h.app.widgets.iter().any(|(w, _)| w == id);
    assert!(SLIDERS.iter().all(|(id, _)| !has(&h, &format!("slider:{id}"))), "Simple has none of them");
    click(&mut h, "button:negativeMode-advanced");
    for (id, _) in SLIDERS {
        assert!(has(&h, &format!("slider:{id}")), "{id}");
    }
    // the accessibility tree names each slider by its visible label
    let ctx = h.view.ctx.clone();
    ctx.enable_accesskit();
    let raw = crate::headless::HeadlessView::raw_input(h.size, h.pixels_per_point, h.time, Vec::new());
    let app = &mut h.app;
    let mut out = ctx.run_ui(raw, |ui| {
        app.logic(ui.ctx());
        app.ui(ui);
    });
    let tree = out.platform_output.accesskit_update.take().expect("an accessibility tree");
    let painted = h.painted_text().join("\n");
    for (_, label) in SLIDERS {
        assert!(painted.contains(label), "{label} is painted");
        assert!(tree.nodes.iter().any(|(_, n)| n.label().is_some_and(|l| l.starts_with(label))), "{label} is named");
    }
    // a drag changes the border and measures once, on release
    let before = negative(&h);
    let r = h.request("ui.dragWidget", json!({"id": "slider:negative.border", "fx": 0.5, "fy": 0.5, "dx": 60.0, "dy": 0.0, "steps": 8}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let after = negative(&h);
    assert_ne!(after.measure_border, before.measure_border, "{after:?}");
    assert_ne!(after.measured, before.measured, "measured again with the new border");
    h.request("engine.execute", json!({"command": "edit.undo", "params": {}}), T);
    h.settle(SETTLE);
    assert_eq!(negative(&h), before, "one undo step");
}

/// Full-screen preview draws no panels: the command leaves it, so the panel it opens is shown.
#[test]
fn the_command_leaves_full_screen_for_the_panel() {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    h.app.ui.fullscreen = true;
    let r = h.request("ui.menu.invoke", json!({"command": "photo.convertNegative"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(!h.app.ui.fullscreen);
    assert_eq!(h.app.ui.right, RightPanel::Negative);
}

/// An armed selector does not follow the selection to a photo whose panel has no row for it: a
/// click there would turn its conversion on.
#[test]
fn an_armed_selector_is_put_away_on_a_photo_without_its_row() {
    let mut h = demo();
    let ids = h.app.session.visible_cloned();
    let (first, second) = (ids[0], ids[1]);
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [first.0]}}), T);
    h.request("ui.menu.invoke", json!({"command": "photo.convertNegative"}), T);
    h.settle(SETTLE);
    click(&mut h, "button:negativeMode-advanced");
    click(&mut h, "icon:negBase");
    assert_eq!(h.app.ui.tool, "negBase");
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [second.0]}}), T);
    h.settle(SETTLE);
    assert_eq!(h.app.ui.right, RightPanel::Negative);
    assert_eq!(h.app.ui.tool, "", "the other photo has no conversion");
    let at = h.app.image_rect.expect("the photo is on screen").center();
    h.request("ui.click", json!({"x": at.x, "y": at.y}), T);
    h.settle(SETTLE);
    let id = h.app.session.active().unwrap();
    assert_eq!(id, second);
    assert!(!negative(&h).enabled, "a click there does not pick");
}

/// Photo ▸ Convert Negative pressed (a custom shortcut) in the middle of a targeted-adjustment drag
/// finishes the drag: the conversion's edits are their own undo steps, not part of the drag's.
#[test]
fn the_menu_entry_mid_drag_finishes_the_targeted_adjustment() {
    let mut h = demo();
    h.settle(SETTLE);
    h.app.run("develop.beginInteraction", json!({"label": "Targeted Adjustment"})).unwrap();
    assert!(h.app.session.interaction.is_some());
    h.app.ui.tool = "tat:hue".into();
    h.app.gesture = Some(crate::panels::detail::Gesture::Targeted { at: lightcraft_geom::Point::new(0.5, 0.5), acc: 0.0 });
    let r = h.request("ui.menu.invoke", json!({"command": "photo.convertNegative"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.gesture.is_none() && h.app.session.interaction.is_none(), "the drag is finished");
    h.app.run("develop.negative", json!({"preset": "portra400"})).unwrap();
    h.app.run("edit.undo", json!({})).unwrap();
    h.settle(SETTLE);
    let n = negative(&h);
    assert!(n.enabled && n.preset == "Standard", "one undo takes back the preset only: {n:?}");
}

/// Arming a selector in the middle of a targeted-adjustment drag finishes the drag: the pick is its
/// own undo step. Arming with no drag edits nothing.
#[test]
fn arming_a_selector_mid_drag_finishes_the_targeted_adjustment() {
    for tool in ["negBase", "negGray"] {
        let mut h = demo();
        h.settle(SETTLE);
        h.request("ui.menu.invoke", json!({"command": "photo.convertNegative"}), T);
        h.settle(SETTLE);
        click(&mut h, "button:negativeMode-advanced");
        let id = h.app.session.active().unwrap();
        let before = h.app.session.develop_of(id);
        h.request("ui.menu.invoke", json!({"command": format!("tool.{tool}")}), T);
        h.settle(SETTLE);
        assert_eq!(h.app.ui.tool, tool);
        assert_eq!(h.app.session.develop_of(id), before, "arming edits nothing");
        h.app.run("develop.beginInteraction", json!({"label": "Targeted Adjustment"})).unwrap();
        assert!(h.app.session.interaction.is_some());
        h.app.gesture = Some(crate::panels::detail::Gesture::Targeted { at: lightcraft_geom::Point::new(0.5, 0.5), acc: 0.0 });
        let r = h.request("ui.menu.invoke", json!({"command": format!("tool.{tool}")}), T);
        assert_eq!(r["ok"], true, "{r}");
        assert!(h.app.gesture.is_none() && h.app.session.interaction.is_none(), "the drag is finished by arming {tool}");
        assert_eq!(h.app.ui.tool, tool);
    }
}

/// A scan of 360 x 240 pixels: holder, film base with sprocket holes, and a textured frame at
/// `[0.15, 0.2, 0.85, 0.8]`.
fn film_scan() -> lightcraft_raster::Rgb32f {
    let (w, h) = (360usize, 240usize);
    let mut img = lightcraft_raster::Rgb32f::new(w, h);
    for (i, px) in img.data.iter_mut().enumerate() {
        let (u, v) = ((i % w) as f32 / w as f32, (i / w) as f32 / h as f32);
        *px = if !(0.04..0.96).contains(&u) || !(0.08..0.92).contains(&v) {
            [0.004; 3]
        } else if (0.15..0.85).contains(&u) && (0.2..0.8).contains(&v) {
            let k = 0.3 + 0.2 * ((u * 40.0).sin() + (v * 50.0).cos());
            [0.8 * k, 0.45 * k, 0.2 * k]
        } else if (u * 22.0).fract() > 0.3 && (u * 22.0).fract() < 0.7 && ((0.1..0.15).contains(&v) || (0.85..0.9).contains(&v)) {
            [0.95; 3]
        } else {
            [0.8, 0.45, 0.2]
        };
    }
    img
}

/// The Crop to Frame button crops the active photo to the frame of its scan.
#[test]
fn the_crop_to_frame_button_crops_the_active_photo() {
    let mut h = demo();
    let id = h.app.session.active().unwrap();
    h.app.session.media.insert(id, lightcraft_engine::media::SourceLevel::Preview, std::sync::Arc::new(film_scan()));
    h.request("ui.menu.invoke", json!({"command": "photo.convertNegative"}), T);
    h.settle(SETTLE);
    let crop = |h: &Headless| h.app.session.develop_of(id).unwrap().crop.geometry.rect;
    let before = crop(&h);
    click(&mut h, "button:negative-crop-frame");
    let r = crop(&h);
    assert_ne!(r, before, "the crop changed");
    assert!(r.x0 >= 0.14 && r.x1 <= 0.86 && r.y0 >= 0.19 && r.y1 <= 0.81, "{r:?} lies in the frame");
    assert!(r.width() * r.height() > 0.9 * 0.7 * 0.6, "{r:?} covers most of it");
}

/// A 35 mm strip to scale (6.5 px per mm) on a 480 x 320 scan: holder, holes and a 36 x 24 mm frame.
fn strip_scan() -> lightcraft_raster::Rgb32f {
    let (w, h, k) = (480usize, 320usize, 6.5f32);
    let (centre, start, pitch) = (165.0f32, 130.0f32, 38.0 * 6.5);
    let mut img = lightcraft_raster::Rgb32f::new(w, h);
    for (i, px) in img.data.iter_mut().enumerate() {
        let (x, y) = ((i % w) as f32 + 0.5, (i / w) as f32 + 0.5);
        let t = y - centre;
        let from_edge = 17.5 * k - t.abs();
        let rel = (x - start).rem_euclid(pitch);
        *px = if from_edge < 0.0 {
            [0.004; 3]
        } else if from_edge > 2.0 * k
            && from_edge < 4.0 * k
            && (x - 3.0).rem_euclid(4.75 * k) > 0.975 * k
            && (x - 3.0).rem_euclid(4.75 * k) < 3.775 * k
        {
            [1.4, 1.2, 1.1]
        } else if rel < 36.0 * k && t.abs() < 12.0 * k {
            let q = 0.3 + 0.2 * ((x * 0.1).sin() + (y * 0.07).cos());
            [0.8 * q, 0.45 * q, 0.2 * q]
        } else {
            [0.8, 0.45, 0.2]
        };
    }
    img
}

/// Opens a dropdown of the Convert Negative panel and picks a row.
fn choose(h: &mut Headless, id: &str, key: &str) {
    click(h, &format!("dropdown:{id}"));
    click(h, &format!("{id}:{key}"));
}

/// Clicks Crop to Frame and returns the toast it raised (read before the settling that follows a
/// click lets the toast expire).
fn crop_and_toast(h: &mut Headless) -> String {
    let r = h.request("ui.clickWidget", json!({"id": "button:negative-crop-frame"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let text = toast(h);
    h.settle(SETTLE);
    text
}

fn toast(h: &Headless) -> String {
    h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default()
}

/// The Film format and Method choices are remembered in the settings and reach `crop.toFilmFrame`:
/// the holder method declines a scan with no film structure and a format that does not fit, and says
/// so; the toasts name the method that found the frame.
#[test]
fn the_format_and_method_choices_reach_the_crop_command() {
    let mut h = demo();
    let id = h.app.session.active().unwrap();
    h.app.session.media.insert(id, lightcraft_engine::media::SourceLevel::Preview, std::sync::Arc::new(film_scan()));
    h.request("ui.menu.invoke", json!({"command": "photo.convertNegative"}), T);
    h.settle(SETTLE);
    let crop = |h: &Headless| h.app.session.develop_of(id).unwrap().crop.geometry.rect;
    let before = crop(&h);
    assert_eq!((h.app.ui.settings.film_format.as_str(), h.app.ui.settings.frame_method.as_str()), ("auto", "auto"));

    // Film holder on a scan whose holder and holes are not those of a film format: declined, nothing changes
    choose(&mut h, "negative-frameMethod", "holder");
    assert_eq!(h.app.ui.settings.frame_method, "holder");
    let text = crop_and_toast(&mut h);
    assert_eq!(crop(&h), before, "a declined frame changes nothing");
    assert!(text.contains("method tried: holder"), "{text}");

    // Picture finds it, and says so
    choose(&mut h, "negative-frameMethod", "picture");
    let text = crop_and_toast(&mut h);
    assert_ne!(crop(&h), before);
    assert!(text.contains("from the picture"), "{text}");

    // a scan to scale: the holder method finds it; a format that does not fit is declined
    h.app.session.media.insert(id, lightcraft_engine::media::SourceLevel::Preview, std::sync::Arc::new(strip_scan()));
    h.request("edit.undo", json!({}), T);
    h.settle(SETTLE);
    let before = crop(&h);
    choose(&mut h, "negative-frameMethod", "holder");
    choose(&mut h, "negative-frameFormat", "6x6");
    assert_eq!(h.app.ui.settings.film_format, "6x6");
    let text = crop_and_toast(&mut h);
    assert_eq!(crop(&h), before, "the 6x6 format does not fit a 35 mm strip");
    assert!(text.contains("format"), "{text}");
    choose(&mut h, "negative-frameFormat", "auto");
    let text = crop_and_toast(&mut h);
    assert_ne!(crop(&h), before);
    assert!(text.contains("from the film holder"), "{text}");
}

/// A blank frame of film base has no tonal range to measure: the menu entry still converts it and
/// opens the panel, and says why there is no measurement.
#[test]
fn the_menu_entry_converts_a_flat_frame_and_toasts_that_it_was_not_measured() {
    use lightcraft_engine::media::SourceLevel;
    let mut h = demo();
    let id = h.app.session.active().unwrap();
    let img = std::sync::Arc::new(lightcraft_raster::Rgb32f::from_fn(48, 32, |_, _| [0.8, 0.5, 0.3]));
    h.app.session.media.insert(id, SourceLevel::Thumb, img.clone());
    h.app.session.media.insert(id, SourceLevel::Preview, img);
    let r = h.request("ui.menu.invoke", json!({"command": "photo.convertNegative"}), T);
    assert_eq!(r["ok"], true, "{r}");
    // (read before settling: the toast expires on the app clock that settling moves on)
    let toast = toast_text(&h);
    assert!(toast.contains("could not be measured"), "{toast}");
    h.settle(SETTLE);
    assert_eq!((h.app.ui.right, h.app.ui.view), (RightPanel::Negative, ViewMode::Detail));
    let n = negative(&h);
    assert!(n.enabled && n.measured.is_none(), "{n:?}");
    h.app.ui.toast = None;
    h.request("ui.menu.invoke", json!({"command": "tool.done"}), T);
    let again = h.request("ui.menu.invoke", json!({"command": "photo.convertNegative"}), T);
    assert_eq!(again["ok"], true, "{again}");
    assert_eq!(h.app.ui.right, RightPanel::Negative);
    assert!(h.app.ui.toast.as_ref().is_none_or(|t| !t.0.contains("could not be measured")));
}

fn select(h: &mut Headless, n: usize) -> Vec<u64> {
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().map(|p| p.0).take(n).collect();
    assert_eq!(ids.len(), n);
    h.app.run("library.select", json!({"ids": ids, "active": ids[0]})).unwrap();
    ids
}

fn negative_of(h: &Headless, id: u64) -> lightcraft_develop::Negative {
    h.app.session.develop_of(lightcraft_catalog::PhotoId(id)).unwrap().negative.clone()
}

/// The menu entry converts every selected photo, each measured, and the roll button is there only while several are selected.
#[test]
fn the_menu_entry_converts_the_selection_and_the_roll_button_needs_several_photos() {
    let mut h = demo();
    let ids = select(&mut h, 3);
    let r = h.request("ui.menu.invoke", json!({"command": "photo.convertNegative"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    for id in &ids {
        let n = negative_of(&h, *id);
        assert!(n.enabled && n.measured.is_some(), "{id}: {n:?}");
    }
    assert_eq!(h.app.ui.right, RightPanel::Negative);
    assert!(h.app.widgets.iter().any(|(w, _)| w == "button:negative-roll"), "the roll button shows with three photos selected");
    // the button measures the three together
    click_unsettled(&mut h, "button:negative-roll");
    finish_job(&mut h.app, crate::negative_task::ROLL_LABEL);
    let toast = toast_text(&h);
    assert!(toast.contains("as a roll"), "{toast}");
    h.settle(SETTLE);
    let m = negative_of(&h, ids[0]).measured;
    assert!(ids.iter().all(|id| negative_of(&h, *id).measured == m), "one measurement on every frame");
    // one photo selected: no roll button
    select(&mut h, 1);
    h.settle(SETTLE);
    assert!(!h.app.widgets.iter().any(|(w, _)| w == "button:negative-roll"), "no roll button for one photo");
}

/// Frames of a selection that can't be measured are counted in the toast, and still convert.
#[test]
fn the_menu_entry_toasts_how_many_selected_frames_were_not_measured() {
    use lightcraft_engine::media::SourceLevel;
    let mut h = demo();
    let ids = select(&mut h, 3);
    let flat = std::sync::Arc::new(lightcraft_raster::Rgb32f::from_fn(48, 32, |_, _| [0.8, 0.5, 0.3]));
    for id in &ids[1..] {
        h.app.session.media.insert(lightcraft_catalog::PhotoId(*id), SourceLevel::Thumb, flat.clone());
        h.app.session.media.insert(lightcraft_catalog::PhotoId(*id), SourceLevel::Preview, flat.clone());
    }
    let r = h.request("ui.menu.invoke", json!({"command": "photo.convertNegative"}), T);
    assert_eq!(r["ok"], true, "{r}");
    finish_job(&mut h.app, crate::negative_task::CONVERT_LABEL);
    let toast = toast_text(&h);
    assert!(toast.contains("2 frames could not be measured"), "{toast}");
    h.settle(SETTLE);
    assert!(ids.iter().all(|id| negative_of(&h, *id).enabled), "all three convert");
    assert!(negative_of(&h, ids[0]).measured.is_some() && negative_of(&h, ids[1]).measured.is_none());
}

fn flatten(h: &mut Headless, id: u64) {
    use lightcraft_engine::media::SourceLevel;
    let flat = std::sync::Arc::new(lightcraft_raster::Rgb32f::from_fn(48, 32, |_, _| [0.8, 0.5, 0.3]));
    h.app.session.media.insert(lightcraft_catalog::PhotoId(id), SourceLevel::Thumb, flat.clone());
    h.app.session.media.insert(lightcraft_catalog::PhotoId(id), SourceLevel::Preview, flat);
}

/// The selection decides what the menu entry converts, also when it leaves out the active photo.
#[test]
fn the_menu_entry_converts_the_selected_photos_and_not_an_active_one_outside_them() {
    let mut h = demo();
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().map(|p| p.0).take(3).collect();
    h.app.run("library.select", json!({"ids": [ids[1], ids[2]], "active": ids[0]})).unwrap();
    let r = h.request("ui.menu.invoke", json!({"command": "photo.convertNegative"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(negative_of(&h, ids[1]).enabled && negative_of(&h, ids[2]).enabled, "the selected photos convert");
    assert!(!negative_of(&h, ids[0]).enabled, "the active photo outside the selection does not");
    // all selected photos ready: nothing to convert, the panel still opens
    let r = h.request("ui.menu.invoke", json!({"command": "photo.convertNegative"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(!negative_of(&h, ids[0]).enabled);
    assert_eq!(h.app.ui.right, RightPanel::Negative);
}

/// A paste from the bottom bar that leaves a frame unmeasured keeps the toast that says so.
#[test]
fn the_bottom_bar_paste_keeps_the_not_measured_toast() {
    let mut h = demo();
    let ids = select(&mut h, 2);
    let r = h.request("engine.execute", json!({"command": "develop.negative", "params": {}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.run("develop.copy", json!({"groups": ["convertNegative"]})).unwrap();
    flatten(&mut h, ids[1]);
    h.app.run("library.select", json!({"ids": [ids[1]], "active": ids[1]})).unwrap();
    h.settle(SETTLE);
    click_unsettled(&mut h, "button:copySettings");
    // (the frame is measured in the background)
    finish_job(&mut h.app, crate::negative_task::PASTE_LABEL);
    let toast = toast_text(&h);
    assert!(toast.contains("could not be measured"), "{toast}");
    // one frame: the reason, not a count
    assert!(!toast.contains("1 frame"), "{toast}");
    h.settle(SETTLE);
    assert!(negative_of(&h, ids[1]).enabled, "the conversion was pasted");
}

/// A crop with no pixels at the size of the scan, set on photo `id`.
fn empty_crop(h: &mut Headless, id: u64) {
    h.app.run("library.select", json!({"ids": [id], "active": id})).unwrap();
    h.app.run("develop.merge", json!({"settings": {"crop": {"geometry": {"rect": {"x0": 0.5, "y0": 0.0, "x1": 0.5001, "y1": 1.0}}}}})).unwrap();
}

/// A roll that fails says why, and one that skips frames counts them without saying they had no pixels.
#[test]
fn the_roll_button_toasts_its_error_and_the_skipped_count_is_neutral() {
    let mut h = demo();
    let ids = select(&mut h, 3);
    h.request("ui.menu.invoke", json!({"command": "photo.convertNegative"}), T);
    h.settle(SETTLE);
    empty_crop(&mut h, ids[2]);
    h.app.run("develop.negativeRoll", json!({"photos": ids})).unwrap();
    finish_job(&mut h.app, crate::negative_task::ROLL_LABEL);
    let toast = toast_text(&h);
    assert!(toast.contains("1 could not be measured") && !toast.contains("no pixels"), "{toast}");
    empty_crop(&mut h, ids[0]);
    empty_crop(&mut h, ids[1]);
    h.app.run("library.select", json!({"ids": ids, "active": ids[0]})).unwrap();
    h.settle(SETTLE);
    h.app.ui.toast = None;
    click_unsettled(&mut h, "button:negative-roll");
    finish_job(&mut h.app, crate::negative_task::ROLL_LABEL);
    let toast = toast_text(&h);
    assert!(toast.contains("no frame has pixels to measure") && !toast.contains("as a roll"), "the error is shown: {toast:?}");
}

// The conversion of a selection and the roll measurement read their frames on a worker thread.

fn bare() -> LightcraftApp {
    LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() })
}

/// The first `n` photos of a demo session, each with a small scan that has a tonal range, selected.
fn small_frames(app: &mut LightcraftApp, n: usize) -> Vec<u64> {
    let ids: Vec<u64> = app.session.visible_cloned().iter().map(|p| p.0).take(n).collect();
    assert_eq!(ids.len(), n);
    small_scans(app, &ids);
    app.run("library.select", json!({"ids": ids, "active": ids[0]})).unwrap();
    ids
}

/// Gives each of `ids` a small scan that has a tonal range.
fn small_scans(app: &mut LightcraftApp, ids: &[u64]) {
    use lightcraft_engine::media::SourceLevel;
    for (i, id) in ids.iter().enumerate() {
        let shift = 0.05 * i as f32;
        let scan = std::sync::Arc::new(lightcraft_raster::Rgb32f::from_fn(48, 32, |x, _| {
            let t = x as f32 / 47.0;
            [0.1 + 0.8 * t, 0.08 + 0.6 * t + shift, 0.05 + 0.5 * t]
        }));
        app.session.media.insert(lightcraft_catalog::PhotoId(*id), SourceLevel::Thumb, scan.clone());
        app.session.media.insert(lightcraft_catalog::PhotoId(*id), SourceLevel::Preview, scan);
    }
}

fn app_negative_of(app: &LightcraftApp, id: u64) -> lightcraft_develop::Negative {
    app.session.develop_of(lightcraft_catalog::PhotoId(id)).unwrap().negative.clone()
}

/// The activity rows now: kind, label, whether the row can stop.
fn job_rows(app: &LightcraftApp) -> Vec<(&'static str, String, bool)> {
    app.session.activity.list().into_iter().map(|t| (t.kind, t.label, t.cancellable)).collect()
}

fn finish_job(app: &mut LightcraftApp, label: &str) {
    // (the coverage allowance: the conversion of demo photos runs past the native limit under instrumentation)
    let timeout = crate::headless::test_wait(Duration::from_secs(60));
    assert!(crate::tasks::wait_for(app, &egui::Context::default(), label, timeout), "{label} did not end");
}

fn app_toast(app: &LightcraftApp) -> String {
    app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default()
}

/// A conversion of a selection answers at once, shows one row while it reads, leaves the session as it was until it
/// ends, and then writes every frame, converted and measured, as one undo step.
#[test]
fn converting_a_selection_runs_in_the_background_and_commits_once() {
    use crate::negative_task::CONVERT_LABEL;
    let mut app = bare();
    let ids = small_frames(&mut app, 3);
    let commits = app.session.commits();
    let reply = app.run("develop.negative", json!({"photos": ids})).unwrap();
    assert_eq!(reply["pending"], true, "{reply}");
    assert_eq!(app.session.commits(), commits, "reading does not change the session");
    assert!(ids.iter().all(|id| !app_negative_of(&app, *id).enabled));
    assert_eq!(job_rows(&app), [("convertNegatives", CONVERT_LABEL.to_string(), true)]);
    finish_job(&mut app, CONVERT_LABEL);
    assert!(job_rows(&app).is_empty(), "the row goes with the job");
    assert_eq!(app.session.commits(), commits + 1, "one undo step");
    assert!(ids.iter().all(|id| app_negative_of(&app, *id).enabled && app_negative_of(&app, *id).measured.is_some()));
    app.run("edit.undo", json!({})).unwrap();
    assert!(ids.iter().all(|id| !app_negative_of(&app, *id).enabled), "one undo takes all of them back");
}

/// Several named photos are read in the background also when no photo is active, and the menu entry says the
/// conversion is pending, not done.
#[test]
fn converting_named_photos_with_no_active_photo_runs_in_the_background() {
    use crate::negative_task::CONVERT_LABEL;
    let mut app = bare();
    let ids = small_frames(&mut app, 3);
    app.session.selection = lightcraft_engine::Selection { ids: Vec::new(), active: None };
    assert!(app.session.active().is_none());
    let reply = app.run("develop.negative", json!({"photos": ids})).unwrap();
    assert_eq!(reply["pending"], true, "{reply}");
    assert!(ids.iter().all(|id| !app_negative_of(&app, *id).enabled), "nothing is converted in place");
    finish_job(&mut app, CONVERT_LABEL);
    assert!(ids.iter().all(|id| app_negative_of(&app, *id).enabled));
    // the menu entry over a selection answers pending too, not `converted: true`
    app.run("edit.undo", json!({})).unwrap();
    app.run("library.select", json!({"ids": ids, "active": ids[0]})).unwrap();
    let reply = app.run("photo.convertNegative", json!({})).unwrap();
    assert_eq!((reply["converted"].clone(), reply["pending"].clone()), (json!(false), json!(true)), "{reply}");
    finish_job(&mut app, CONVERT_LABEL);
}

/// The roll measurement does the same, and says how many frames it measured when it ends.
#[test]
fn measuring_a_roll_runs_in_the_background_and_commits_once() {
    use crate::negative_task::ROLL_LABEL;
    let mut app = bare();
    let ids = small_frames(&mut app, 3);
    let commits = app.session.commits();
    let reply = app.run("develop.negativeRoll", json!({})).unwrap();
    assert_eq!(reply["pending"], true, "{reply}");
    assert_eq!(app.session.commits(), commits);
    assert!(ids.iter().all(|id| app_negative_of(&app, *id).measured.is_none()));
    assert_eq!(job_rows(&app), [("measureRoll", ROLL_LABEL.to_string(), true)]);
    finish_job(&mut app, ROLL_LABEL);
    assert!(job_rows(&app).is_empty());
    assert_eq!(app.session.commits(), commits + 1);
    let m = app_negative_of(&app, ids[0]).measured;
    assert!(m.is_some() && ids.iter().all(|id| app_negative_of(&app, *id).measured == m), "one measurement on every frame");
    assert!(app_toast(&app).contains("as a roll"), "{}", app_toast(&app));
}

/// A second start while one job runs is refused.
#[test]
fn a_second_negative_job_is_refused_while_one_runs() {
    use crate::negative_task::CONVERT_LABEL;
    let mut app = bare();
    let ids = small_frames(&mut app, 2);
    app.run("develop.negative", json!({"photos": ids})).unwrap();
    for (id, params) in [("develop.negative", json!({"photos": ids})), ("develop.negativeRoll", json!({}))] {
        let e = app.run(id, params).unwrap_err();
        assert!(e.contains("already running"), "{e}");
    }
    finish_job(&mut app, CONVERT_LABEL);
}

/// A frame edited while the job reads: nothing is written, and the toast says a frame was edited.
#[test]
fn an_edit_while_a_negative_job_reads_discards_its_result() {
    use crate::negative_task::{CONVERT_LABEL, ROLL_LABEL};
    for (command, params, label) in [("develop.negative", true, CONVERT_LABEL), ("develop.negativeRoll", false, ROLL_LABEL)] {
        let mut app = bare();
        let ids = small_frames(&mut app, 3);
        app.run(command, if params { json!({"photos": ids}) } else { json!({}) }).unwrap();
        app.run("develop.set", json!({"control": "light.exposure", "value": 1.0})).unwrap();
        let commits = app.session.commits();
        finish_job(&mut app, label);
        assert_eq!(app.session.commits(), commits, "{command}: nothing is written");
        assert!(ids.iter().all(|id| !app_negative_of(&app, *id).enabled && app_negative_of(&app, *id).measured.is_none()), "{command}");
        let toast = app_toast(&app);
        assert!(toast.contains("photos was edited"), "{command}: {toast}");
    }
}

/// The row's ✕ stops the job: nothing is written, and the toast says it stopped.
#[test]
fn stopping_a_negative_job_writes_nothing() {
    use crate::negative_task::{CONVERT_LABEL, ROLL_LABEL};
    for (command, params, label) in [("develop.negative", true, CONVERT_LABEL), ("develop.negativeRoll", false, ROLL_LABEL)] {
        let mut app = bare();
        let ids = small_frames(&mut app, 3);
        app.run(command, if params { json!({"photos": ids}) } else { json!({}) }).unwrap();
        let commits = app.session.commits();
        let row = app.session.activity.list().into_iter().find(|t| t.label == label).expect("its row");
        app.session.activity.cancel(row.id).unwrap();
        finish_job(&mut app, label);
        assert_eq!(app.session.commits(), commits, "{command}");
        assert!(ids.iter().all(|id| !app_negative_of(&app, *id).enabled && app_negative_of(&app, *id).measured.is_none()), "{command}");
        assert!(app_toast(&app).contains("stopped"), "{command}: {}", app_toast(&app));
    }
}

/// With `wait: true` the engine's command runs in place: its own result, no row, nothing pending.
#[test]
fn wait_runs_the_negative_commands_in_place() {
    let mut app = bare();
    let ids = small_frames(&mut app, 3);
    let r = app.run("develop.negative", json!({"photos": ids, "wait": true})).unwrap();
    assert!(r.get("pending").is_none() && r["photos"].as_array().is_some_and(|p| p.len() == 3), "{r}");
    assert!(job_rows(&app).is_empty() && app.tasks.is_empty());
    assert!(ids.iter().all(|id| app_negative_of(&app, *id).measured.is_some()));
    let r = app.run("develop.negativeRoll", json!({"wait": true})).unwrap();
    assert!(r.get("pending").is_none() && r["measured"].as_array().is_some_and(|p| p.len() == 3), "{r}");
    assert!(job_rows(&app).is_empty() && app.tasks.is_empty());
}

// Paste, Paste from Previous and Sync that bring a conversion without its measurement read the targets' scans on a
// worker thread too.

/// The paste commands, each readied on three small frames: the first converted and measured, the other two the
/// targets → (the frames, the call that pastes the conversion without the measurement onto the targets).
fn paste_ready(command: &str) -> (LightcraftApp, Vec<u64>, serde_json::Value) {
    paste_ready_in(bare(), command)
}

/// [`paste_ready`] in `app`.
fn paste_ready_in(mut app: LightcraftApp, command: &str) -> (LightcraftApp, Vec<u64>, serde_json::Value) {
    let ids = small_frames(&mut app, 3);
    app.run("library.select", json!({"ids": [ids[0]], "active": ids[0]})).unwrap();
    app.run("develop.negative", json!({"wait": true})).unwrap();
    assert!(app_negative_of(&app, ids[0]).measured.is_some());
    let only = json!({"groups": ["convertNegative"]});
    match command {
        "develop.paste" => {
            app.run("develop.copy", only.clone()).unwrap();
            app.run("library.select", json!({"ids": [ids[1], ids[2]], "active": ids[1]})).unwrap();
        }
        "develop.pastePrevious" => {
            app.run("library.select", json!({"ids": [ids[1], ids[2]], "active": ids[1]})).unwrap();
        }
        _ => {
            app.run("library.select", json!({"ids": ids, "active": ids[0]})).unwrap();
        }
    }
    (app, ids, only)
}

const PASTES: [&str; 3] = ["develop.paste", "develop.pastePrevious", "develop.sync"];

/// A paste that measures answers at once, shows one row while it reads, leaves the targets as they were until it ends,
/// and then writes each target converted and measured as one undo step.
#[test]
fn pasting_a_conversion_measures_in_the_background_and_commits_once() {
    use crate::negative_task::PASTE_LABEL;
    for command in PASTES {
        let (mut app, ids, params) = paste_ready(command);
        let commits = app.session.commits();
        let reply = app.run(command, params).unwrap();
        assert_eq!((reply["pending"].clone(), reply["frames"].clone()), (json!(true), json!(2)), "{command}: {reply}");
        assert_eq!(app.session.commits(), commits, "{command}: reading does not change the session");
        assert!(ids[1..].iter().all(|id| !app_negative_of(&app, *id).enabled), "{command}: no target is converted unmeasured");
        assert_eq!(job_rows(&app), [("pasteNegatives", PASTE_LABEL.to_string(), true)], "{command}");
        finish_job(&mut app, PASTE_LABEL);
        assert!(job_rows(&app).is_empty(), "{command}: the row goes with the job");
        assert_eq!(app.session.commits(), commits + 1, "{command}: one undo step");
        assert!(ids[1..].iter().all(|id| app_negative_of(&app, *id).enabled && app_negative_of(&app, *id).measured.is_some()), "{command}");
        assert_eq!(app.session.journal.last().map(|(id, _)| id.as_str()), Some(command), "{command}: the call is journaled");
        app.run("edit.undo", json!({})).unwrap();
        assert!(ids[1..].iter().all(|id| !app_negative_of(&app, *id).enabled), "{command}: one undo takes all of them back");
    }
}

/// An edit, a deletion or an undo while the paste reads, or its row's ✕: nothing is written, so no target is left converted
/// without its measurement, and the toast says why.
#[test]
fn a_paste_that_is_stopped_or_overtaken_writes_nothing() {
    use crate::negative_task::PASTE_LABEL;
    for command in PASTES {
        let cases = [("edit", "photos was edited"), ("delete", "photos was removed"), ("undo", "an undo or a redo"), ("stop", "stopped")];
        for (meanwhile, toast) in cases {
            let (mut app, ids, params) = paste_ready(command);
            app.run(command, params).unwrap();
            match meanwhile {
                "edit" => {
                    // (a target: the active photo of a sync is its source)
                    app.run("develop.set", json!({"control": "light.exposure", "value": 1.0, "ids": [ids[1]]})).unwrap();
                }
                "delete" => {
                    app.run("photo.delete", json!({"ids": [ids[2]]})).unwrap();
                }
                "undo" => {
                    app.run("edit.undo", json!({})).unwrap();
                }
                _ => {
                    let row = app.session.activity.list().into_iter().find(|t| t.label == PASTE_LABEL).expect("its row");
                    app.session.activity.cancel(row.id).unwrap();
                }
            }
            let commits = app.session.commits();
            finish_job(&mut app, PASTE_LABEL);
            assert_eq!(app.session.commits(), commits, "{command} {meanwhile}: nothing is written");
            assert!(ids[1..].iter().all(|id| !app_negative_of(&app, *id).enabled), "{command} {meanwhile}");
            assert!(app_toast(&app).contains(toast), "{command} {meanwhile}: {}", app_toast(&app));
        }
    }
}

/// Rating and editing photos that are not targets while the paste reads leave its result as it was: it lands, and
/// the photos keep their own changes.
#[test]
fn a_paste_lands_after_changes_to_other_photos() {
    use crate::negative_task::PASTE_LABEL;
    for command in PASTES {
        let (mut app, ids, params) = paste_ready(command);
        app.run(command, params).unwrap();
        app.run("photo.rate", json!({"ids": [ids[0]], "rating": 3})).unwrap();
        app.run("develop.set", json!({"control": "light.exposure", "value": 0.5, "ids": [ids[0]]})).unwrap();
        let commits = app.session.commits();
        finish_job(&mut app, PASTE_LABEL);
        assert!(commits < app.session.commits(), "{command}: the paste is written: {}", app_toast(&app));
        assert!(ids[1..].iter().all(|id| app_negative_of(&app, *id).enabled && app_negative_of(&app, *id).measured.is_some()), "{command}");
        let other = app.session.develop_of(lightcraft_catalog::PhotoId(ids[0])).map(|d| d.light.exposure).unwrap_or_default();
        assert!(other > 0.0, "{command}: the other photo keeps its edit");
    }
}

/// The journal lists the paste where it was written, after what came while it read, as a call that names its photos
/// (a replay then pastes onto the same photos, whatever the selection); a paste that wrote nothing is not listed.
#[test]
fn a_background_paste_is_journaled_where_it_is_written() {
    use crate::negative_task::PASTE_LABEL;
    for command in PASTES {
        for stop in [false, true] {
            let (mut app, ids, params) = paste_ready(command);
            app.run(command, params).unwrap();
            assert!(app.session.journal.iter().all(|(c, _)| c != command), "{command}: not journaled while it reads");
            app.run("library.select", json!({"ids": [ids[0]], "active": ids[0]})).unwrap();
            if stop {
                let row = app.session.activity.list().into_iter().find(|t| t.label == PASTE_LABEL).expect("its row");
                app.session.activity.cancel(row.id).unwrap();
            }
            finish_job(&mut app, PASTE_LABEL);
            let tail: Vec<&str> = app.session.journal.iter().rev().take(2).rev().map(|(c, _)| c.as_str()).collect();
            if stop {
                assert!(app.session.journal.iter().all(|(c, _)| c != command), "{command}: {tail:?}");
            } else {
                assert_eq!(tail, ["library.select", command], "{command}");
                let (_, call) = app.session.journal.last().unwrap();
                assert_eq!(call["ids"], json!(ids[1..]), "{command}: {call}");
                assert_eq!(call["wait"], json!(true), "{command}: a replay writes it in its place: {call}");
            }
        }
    }
}

/// Runs `journal` on a fresh demo session whose photos `ids` have the scans [`small_scans`] gives, as a replay does.
fn replay(journal: &[(String, serde_json::Value)], ids: &[u64]) -> LightcraftApp {
    let mut app = bare();
    small_scans(&mut app, ids);
    for (command, params) in journal {
        let r = app.run(command, params.clone()).unwrap_or_else(|e| panic!("{command} {params}: {e}"));
        assert!(r.get("pending").is_none(), "{command} {params}: a replayed call writes in its place: {r}");
    }
    assert!(app.tasks.is_empty());
    app
}

/// The settings of `ids` in `app`.
fn settings_of(app: &LightcraftApp, ids: &[u64]) -> Vec<std::sync::Arc<lightcraft_develop::DevelopSettings>> {
    ids.iter().map(|id| app.session.develop_of(lightcraft_catalog::PhotoId(*id)).unwrap()).collect()
}

/// A paste that measures, an edit of another photo while it reads, then Undo: live, Undo takes back what was written
/// last, the paste; a replay of the journal followed by Undo ends in the same state.
#[test]
fn a_replay_of_a_background_paste_and_an_edit_while_it_reads_undoes_what_was_undone_live() {
    use crate::negative_task::PASTE_LABEL;
    for command in PASTES {
        let (mut app, mut ids, params) = paste_ready(command);
        let other = app.session.visible_cloned()[3].0;
        ids.push(other);
        let commits = app.session.commits();
        app.run(command, params).unwrap();
        app.run("library.select", json!({"ids": [other], "active": other})).unwrap();
        app.run("develop.set", json!({"control": "light.exposure", "value": 1.0})).unwrap();
        finish_job(&mut app, PASTE_LABEL);
        assert_eq!(app.session.commits(), commits + 2, "{command}: the edit and the paste are written: {}", app_toast(&app));
        let journal = app.session.journal.clone();
        app.run("edit.undo", json!({})).unwrap();
        assert!(ids[1..3].iter().all(|id| !app_negative_of(&app, *id).enabled), "{command}: Undo takes back the paste");
        let exposure = |app: &LightcraftApp| app.session.develop_of(lightcraft_catalog::PhotoId(other)).unwrap().light.exposure;
        assert_eq!(exposure(&app), 1.0, "{command}: and keeps the edit");
        let mut replayed = replay(&journal, &ids[..3]);
        replayed.run("edit.undo", json!({})).unwrap();
        assert_eq!(exposure(&replayed), 1.0, "{command}: the replay keeps the edit");
        assert_eq!(settings_of(&replayed, &ids), settings_of(&app, &ids), "{command}: the replay ends where the app did");
        // (and before the Undo too: the replay wrote what the paste wrote)
        app.run("edit.redo", json!({})).unwrap();
        replayed.run("edit.redo", json!({})).unwrap();
        assert!(ids[1..3].iter().all(|id| app_negative_of(&replayed, *id).measured.is_some()), "{command}");
        assert_eq!(settings_of(&replayed, &ids), settings_of(&app, &ids), "{command}: the paste replayed");
    }
}

/// A paste is written onto the photos it was asked for when nothing is selected any more by the time its scans are
/// read. Without anything copied, a paste that names its photos is still refused.
#[test]
fn a_background_paste_is_written_when_the_selection_is_cleared_while_it_reads() {
    use crate::negative_task::PASTE_LABEL;
    for command in PASTES {
        let (mut app, ids, params) = paste_ready(command);
        app.run(command, params).unwrap();
        app.run("library.select", json!({"ids": []})).unwrap();
        finish_job(&mut app, PASTE_LABEL);
        assert!(ids[1..].iter().all(|id| app_negative_of(&app, *id).measured.is_some()), "{command}: {}", app_toast(&app));
    }
    let (mut app, ids, _) = paste_ready("develop.paste");
    app.session.clipboard = None;
    let why = app.run("develop.paste", json!({"ids": [ids[1]]})).unwrap_err();
    assert!(why.contains("no settings copied"), "{why}");
}

/// Two pastes that finish in the other order than they started are journaled in the order they were written, which is
/// the order of the undo steps: a replay followed by Undo takes back the same one as Undo did live.
#[test]
fn two_background_pastes_that_finish_in_the_other_order_replay_in_that_order() {
    use crate::negative_task::PASTE_LABEL;
    use lightcraft_engine::cmd::paste::PastePlan;
    let (mut app, ids, only) = paste_ready("develop.paste");
    let call = |id: u64| json!({"ids": [id], "groups": only["groups"]});
    let (first, second) = (call(ids[1]), call(ids[2]));
    let plan_first = PastePlan::new(&mut app.session, "develop.paste", &first).unwrap();
    let plan_second = PastePlan::new(&mut app.session, "develop.paste", &second).unwrap();
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let never = || std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    // (the first one waits until the second one is written)
    crate::negative_task::measure_paste(&mut app, "develop.paste", &first, never(), move |_| {
        wait.recv().ok()?;
        plan_first.run(&std::sync::atomic::AtomicBool::new(false), &|_, _| {})
    })
    .unwrap();
    crate::negative_task::measure_paste(&mut app, "develop.paste", &second, never(), move |_| {
        plan_second.run(&std::sync::atomic::AtomicBool::new(false), &|_, _| {})
    })
    .unwrap();
    let t0 = std::time::Instant::now();
    while app_negative_of(&app, ids[2]).measured.is_none() {
        assert!(t0.elapsed() < crate::headless::test_wait(Duration::from_secs(60)), "the second paste is not written");
        crate::tasks::poll(&mut app, &egui::Context::default());
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(!app_negative_of(&app, ids[1]).enabled, "the first one still reads");
    go.send(()).unwrap();
    finish_job(&mut app, PASTE_LABEL);
    let pasted: Vec<serde_json::Value> = app.session.journal.iter().filter(|(c, _)| c == "develop.paste").map(|(_, p)| p["ids"].clone()).collect();
    assert_eq!(pasted, [json!([ids[2]]), json!([ids[1]])], "in the order they were written");
    let journal = app.session.journal.clone();
    app.run("edit.undo", json!({})).unwrap();
    assert!(!app_negative_of(&app, ids[1]).enabled && app_negative_of(&app, ids[2]).enabled, "Undo takes back the last written");
    let mut replayed = replay(&journal, &ids);
    replayed.run("edit.undo", json!({})).unwrap();
    assert_eq!(settings_of(&replayed, &ids), settings_of(&app, &ids), "the replay ends where the app did");
}

/// A paste whose own settings change while it reads (Copy again, or the source of Paste from Previous edited in a copied
/// group) writes nothing and is not journaled: its journaled call would paste other settings.
#[test]
fn a_background_paste_whose_source_changes_while_it_reads_writes_nothing() {
    use crate::negative_task::PASTE_LABEL;
    for command in ["develop.paste", "develop.pastePrevious"] {
        let (mut app, ids, params) = paste_ready(command);
        let other = app.session.visible_cloned()[3].0;
        app.run(command, params.clone()).unwrap();
        let commits = app.session.commits();
        if command == "develop.paste" {
            app.run("library.select", json!({"ids": [other], "active": other})).unwrap();
            app.run("develop.copy", json!({})).unwrap();
        } else {
            app.run("develop.set", json!({"control": "negative.contrast", "value": 20.0, "ids": [ids[0]]})).unwrap();
        }
        let commits = app.session.commits().max(commits);
        finish_job(&mut app, PASTE_LABEL);
        assert_eq!(app.session.commits(), commits, "{command}: nothing is written");
        assert!(ids[1..].iter().all(|id| !app_negative_of(&app, *id).enabled), "{command}");
        assert!(app_toast(&app).contains("settings it pastes changed"), "{command}: {}", app_toast(&app));
        assert!(app.session.journal.iter().all(|(c, _)| c != command), "{command}: {:?}", app.session.journal);
    }
}

/// A paste whose measuring worker dies (a scan that panics the decoder) wrote nothing: it is not journaled, as a stopped
/// one is not, and the window says it failed.
#[test]
fn a_background_paste_whose_worker_dies_leaves_the_journal() {
    use crate::negative_task::PASTE_LABEL;
    let (mut app, ids, params) = paste_ready("develop.paste");
    let before: Vec<_> = ids.iter().map(|id| app_negative_of(&app, *id)).collect();
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    crate::negative_task::measure_paste(&mut app, "develop.paste", &params, cancel, |_| panic!("a scan the decoder chokes on")).unwrap();
    finish_job(&mut app, PASTE_LABEL);
    assert!(app.session.journal.iter().all(|(c, _)| c != "develop.paste"), "{:?}", app.session.journal);
    assert!(app_toast(&app).contains("failed"), "{}", app_toast(&app));
    let after: Vec<_> = ids.iter().map(|id| app_negative_of(&app, *id)).collect();
    assert_eq!(after, before, "nothing was pasted");
    assert!(app.tasks.is_empty());
}

/// Another paste or sync while one reads is refused; `wait: true` runs the command in place, and so does a paste that
/// measures nothing.
#[test]
fn a_second_paste_is_refused_and_wait_pastes_in_place() {
    use crate::negative_task::PASTE_LABEL;
    let (mut app, ids, params) = paste_ready("develop.paste");
    app.run("develop.paste", params.clone()).unwrap();
    for command in PASTES {
        app.ui.toast = None;
        let e = app.run(command, params.clone()).unwrap_err();
        assert!(e.contains("still measuring"), "{command}: {e}");
        // (the menus, the shortcuts and the grid's menu drop a paste's error: the window says it)
        assert!(app_toast(&app).contains("still measuring"), "{command}: {}", app_toast(&app));
    }
    finish_job(&mut app, PASTE_LABEL);
    app.run("edit.undo", json!({})).unwrap();
    let r = app.run("develop.paste", json!({"wait": true})).unwrap();
    assert!(r.get("pending").is_none() && r["changed"] == 2, "{r}");
    assert!(job_rows(&app).is_empty() && app.tasks.is_empty());
    assert!(ids[1..].iter().all(|id| app_negative_of(&app, *id).measured.is_some()));
    // (the targets have their measurement now: a second paste of the conversion has nothing to read)
    let r = app.run("develop.paste", json!({})).unwrap();
    assert!(r.get("pending").is_none(), "{r}");
    assert!(app.tasks.is_empty());
}

/// A paste or sync that names an `interaction` serial that has ended is refused as the engine refuses it, before any
/// scan is read; one that names the live serial measures in the background and is journaled without it, as the engine
/// journals a call (a replay would find the serial ended).
#[test]
fn a_background_paste_checks_the_interaction_serial_and_journals_without_it() {
    for command in PASTES {
        let (mut app, ids, params) = paste_ready(command);
        // (on the active photo: for a sync it is the source, not a target)
        let serial = app.run("develop.beginInteraction", json!({"label": "Drag"})).unwrap()["interaction"].clone();
        app.run("develop.endInteraction", json!({})).unwrap();
        let mut ended = params.clone();
        ended["interaction"] = serial;
        let e = app.run(command, ended).unwrap_err();
        assert!(e.contains("ended"), "{command}: {e}");
        assert!(job_rows(&app).is_empty() && app.tasks.is_empty(), "{command}: nothing is read");
        assert!(app.session.journal.iter().all(|(c, _)| c != command), "{command}");
        if command == "develop.sync" {
            let live = app.run("develop.beginInteraction", json!({"label": "Drag"})).unwrap()["interaction"].clone();
            let mut named = params.clone();
            named["interaction"] = live;
            let r = app.run(command, named).unwrap();
            assert_eq!(r["pending"], json!(true), "{r}");
            finish_job(&mut app, crate::negative_task::PASTE_LABEL);
            app.run("develop.endInteraction", json!({})).unwrap();
            let (_, journaled) = app.session.journal.iter().rev().find(|(c, _)| c == command).expect("journaled").clone();
            assert!(journaled.get("interaction").is_none(), "{journaled}");
            assert!(ids[1..].iter().all(|id| app_negative_of(&app, *id).measured.is_some()), "{command}");
        }
    }
}

/// A background paste whose copied profile is made for another camera than a target's says that the target kept its own
/// profile, as the paste in place does, instead of plain success.
#[test]
fn a_background_paste_says_which_photos_kept_their_own_profile() {
    use crate::negative_task::PASTE_LABEL;
    let dir = std::env::temp_dir().join(format!("lc-ui-negative-kept-profile-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("s1.xmp");
    std::fs::write(&file, super::kept_profile::made_for("Synthetic S1")).unwrap();
    let mut app = bare();
    let photos: Vec<(u64, bool)> = app.session.catalog.photos().map(|p| (p.id.0, p.meta.camera.contains("Synthetic S1"))).collect();
    let s1 = photos.iter().find(|p| p.1).unwrap().0;
    let others: Vec<u64> = photos.iter().filter(|p| !p.1).map(|p| p.0).take(2).collect();
    assert_eq!(others.len(), 2);
    small_scans(&mut app, &[s1, others[0], others[1]]);
    let r = app.run("profile.import", json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = r["imported"][0]["id"].as_str().unwrap().to_string();
    app.run("library.select", json!({"ids": [s1], "active": s1})).unwrap();
    app.run("develop.profile", json!({"id": id, "amount": 100})).unwrap();
    app.run("develop.negative", json!({"wait": true})).unwrap();
    app.run("develop.copy", json!({"groups": ["profile", "convertNegative"]})).unwrap();
    app.run("library.select", json!({"ids": others, "active": others[0]})).unwrap();
    let r = app.run("develop.paste", json!({})).unwrap();
    assert_eq!(r["pending"], json!(true), "{r}");
    app.ui.toast = None;
    finish_job(&mut app, PASTE_LABEL);
    assert!(others.iter().all(|id| app_negative_of(&app, *id).measured.is_some()), "the paste is written");
    let kept = crate::app::kept_own_profile_text(2).unwrap();
    assert_eq!(app_toast(&app), kept, "the notice, not plain success");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A catalog store whose appends fail while `full` is set (a full drive).
#[derive(Clone, Default)]
struct FullDrive {
    files: lightcraft_catalog::MemStore,
    full: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl FullDrive {
    fn is_full(&self) -> bool {
        self.full.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl lightcraft_catalog::Store for FullDrive {
    fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
        self.files.read(name)
    }
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        if self.is_full() {
            return Err(std::io::Error::other("disk full"));
        }
        self.files.write_atomic(name, data)
    }
    fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        if self.is_full() {
            return Err(std::io::Error::other("disk full"));
        }
        self.files.append(name, data)
    }
    fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
        self.files.truncate(name, len)
    }
    fn describe(&self) -> String {
        "full drive".into()
    }
}

/// A background paste written while the catalog can't be saved stays applied, and the next save writes it: the journal
/// keeps the call, so a replay pastes it too.
#[test]
fn a_background_paste_that_is_applied_but_not_saved_stays_in_the_journal() {
    use crate::negative_task::PASTE_LABEL;
    let drive = FullDrive::default();
    let mut session = lightcraft_engine::Session::new();
    let stores = lightcraft_engine::library::LibraryStores {
        dir: "full".into(),
        catalog: Box::new(drive.clone()),
        files: Box::new(lightcraft_catalog::MemStore::new()),
        on_disk: false,
    };
    session.open_library_in(stores, true).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let (mut app, ids, params) = paste_ready_in(app, "develop.paste");
    let r = app.run("develop.paste", params).unwrap();
    assert_eq!(r["pending"], json!(true), "{r}");
    drive.full.store(true, std::sync::atomic::Ordering::SeqCst);
    finish_job(&mut app, PASTE_LABEL);
    assert!(ids[1..].iter().all(|id| app_negative_of(&app, *id).measured.is_some()), "applied in memory");
    assert!(app.session.unsaved().is_some(), "and waiting to be saved");
    assert!(app.session.journal.iter().any(|(c, _)| c == "develop.paste"), "{:?}", app.session.journal);
    drive.full.store(false, std::sync::atomic::Ordering::SeqCst);
    app.run("library.info", json!({})).unwrap();
    assert!(app.session.unsaved().is_none(), "the retry saved it");
    assert!(app.session.journal.iter().any(|(c, _)| c == "develop.paste"), "{:?}", app.session.journal);
}
