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
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.settle(SETTLE);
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
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert!(toast.contains("could not be measured"), "{toast}");
    h.settle(SETTLE);
    assert_eq!((h.app.ui.right, h.app.ui.view), (RightPanel::Negative, ViewMode::Detail));
    let n = negative(&h);
    assert!(n.enabled && n.measured.is_none(), "{n:?}");
}
