//! #2059: the profile dropdown and its submenus stay inside the window. A folder of many imported
//! profiles used to make its submenu run past the window's bottom edge, and the profiles below it
//! could not be reached.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(5);
const SETTLE: Duration = Duration::from_secs(10);
const FOLDER: &str = "Imported";

fn widget(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r)
}

fn go(h: &mut Headless, method: &str, id: &str) {
    let r = h.request(method, json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{method} {id}: {r}");
    h.settle(SETTLE);
}

#[test]
fn a_folder_of_many_imported_profiles_scrolls_inside_the_window() {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    for i in 0..80 {
        app.session.lut_profiles.push(lightcraft_engine::cmd::lut_profiles::LutProfile {
            id: format!("lut:imported-{i}"),
            name: format!("Imported {i}"),
            group: FOLDER.into(),
            file: String::new(),
            look: None,
        });
    }
    let mut h = Headless::new(app, [1200.0, 900.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.right = crate::state::RightPanel::Edit;
    h.settle(SETTLE);
    go(&mut h, "ui.clickWidget", "dropdown:profile");
    let menu = widget(&h, "menu-level:1").expect("the profile menu is open");
    assert!(menu.bottom() <= h.size.y + 0.5, "the profile menu {menu:?} runs past the window's bottom {}", h.size.y);
    go(&mut h, "ui.hoverWidget", &format!("profileMenu:lutGroupMenu:{FOLDER}"));
    let sub = widget(&h, "menu-level:2").expect("the imported folder's submenu is open");
    assert!(sub.bottom() <= h.size.y + 0.5, "the submenu {sub:?} runs past the window's bottom {}", h.size.y);
    // Its 80 rows don't all fit: some are scrolled out of view rather than drawn off screen.
    let rows: Vec<egui::Rect> = (0..80).filter_map(|i| widget(&h, &format!("profileMenu:group:lut:imported-{i}"))).collect();
    assert!(!rows.is_empty(), "no imported profile rows drawn");
    assert!(rows.iter().any(|r| !sub.contains_rect(*r)), "every row fits a 900 pt window");
}

/// A favourite or recent imported profile made for another camera than the active photo's is left out of the
/// dropdown's Favorites and Recent and its groups, and out of the profile browser's Favorites: clicking it could only
/// be refused. A profile for any camera stays, and the favourite itself is kept.
#[test]
fn other_cameras_profiles_stay_out_of_favorites_recent_and_the_browser() {
    use lightcraft_engine::cmd::lut_profiles::{LookInfo, LutProfile};
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let photo = app.session.active().expect("an active photo");
    let mine = app.session.catalog.photo(photo).unwrap().meta.camera.clone();
    let look = |camera: &str| Some(LookInfo { camera_model: camera.into(), supports_amount: true, ..Default::default() });
    for (id, group, camera) in [("lut:cam-other", "Other Camera Looks", "Nobody Cam ZZ"), ("lut:cam-any", "Any Camera Looks", "")] {
        let p = LutProfile { id: id.into(), name: id.into(), group: group.into(), file: String::new(), look: look(camera) };
        p.publish(&mut app.session.media.imported_profiles, None, None);
        app.session.lut_profiles.push(p);
        app.session.profile_favorites.push(id.into());
        app.session.note_profile_used(id);
    }
    assert!(!lightcraft_pipeline::imported::camera_matches("Nobody Cam ZZ", &mine));
    // the browser's Favorites
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    crate::theme::apply(&ctx);
    let mut widgets = Vec::new();
    for frame in 0..3 {
        let raw = crate::headless::HeadlessView::raw_input(egui::vec2(400.0, 4000.0), 1.0, frame as f64 / 60.0, vec![]);
        let mut out = ctx.run_ui(raw, |ui| {
            egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| crate::panels::profiles::show(&mut app, ui, photo));
        });
        out.textures_delta.clear();
        widgets = crate::widgets::take_registry(&ctx);
    }
    let has = |w: &[(String, egui::Rect)], id: &str| w.iter().any(|(x, _)| x == id);
    assert!(has(&widgets, "profileCell:fav:lut:cam-any"), "a profile for any camera stays");
    assert!(!has(&widgets, "profileCell:fav:lut:cam-other"), "the other camera's favourite is left out of the browser");
    assert!(!has(&widgets, "profileCell:lut:cam-other"), "and out of its group");
    // the dropdown
    let mut h = Headless::new(app, [1200.0, 900.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.right = crate::state::RightPanel::Edit;
    h.settle(SETTLE);
    go(&mut h, "ui.clickWidget", "dropdown:profile");
    assert!(widget(&h, "profileMenu:fav:lut:cam-any").is_some(), "a profile for any camera stays in Favorites");
    assert!(widget(&h, "profileMenu:recent:lut:cam-any").is_some(), "and in Recent");
    assert!(widget(&h, "profileMenu:fav:lut:cam-other").is_none(), "left out of Favorites");
    assert!(widget(&h, "profileMenu:recent:lut:cam-other").is_none(), "left out of Recent");
    assert!(widget(&h, "profileMenu:lutGroupMenu:Other Camera Looks").is_none(), "left out of the groups");
    assert!(h.app.session.profile_favorites.iter().any(|f| f == "lut:cam-other"), "the favourite is kept");
}

/// The browser brings back the last hovered profile's preview while the pointer rests on an empty part of it, only for
/// a profile it still offers the photo: one imported again for another camera since is gone from the list, and its
/// preview and "Profile: …" label go with it (issue #5774). Before, the saved hover was restored whatever the camera.
#[test]
fn the_browser_does_not_restore_a_hover_for_a_profile_that_no_longer_fits() {
    use lightcraft_engine::cmd::lut_profiles::{LookInfo, LutProfile};
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let photo = app.session.active().expect("an active photo");
    let id = "lut:hover-refit";
    let made_for = |camera: &str| LutProfile {
        id: id.into(),
        name: "Hover Refit".into(),
        group: "Refit Looks".into(),
        file: String::new(),
        look: Some(LookInfo { camera_model: camera.into(), supports_amount: true, ..Default::default() }),
    };
    let p = made_for("");
    p.publish(&mut app.session.media.imported_profiles, None, None);
    app.session.lut_profiles.push(p);
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    crate::theme::apply(&ctx);
    // the pointer rests below the last row: in the browser, on no profile
    let size = egui::vec2(400.0, 4000.0);
    let rest = vec![egui::Event::PointerMoved(egui::pos2(200.0, 3990.0))];
    let saved = egui::Id::unique("last-profile-hover");
    let frame = |app: &mut LightcraftApp, n: u32| {
        app.hover_preview = None;
        let raw = crate::headless::HeadlessView::raw_input(size, 1.0, f64::from(n) / 60.0, rest.clone());
        let mut out = ctx.run_ui(raw, |ui| {
            egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| crate::panels::profiles::show(app, ui, photo));
        });
        out.textures_delta.clear();
    };
    frame(&mut app, 0);
    ctx.data_mut(|m| m.insert_temp(saved, (photo, id.to_string())));
    frame(&mut app, 1);
    let label = app.hover_preview.as_ref().map(|h| h.label.clone());
    assert_eq!(label.as_deref(), Some("Profile: Hover Refit"), "a profile that fits is previewed again");
    // imported again for another camera: no longer offered, not previewed
    let other = made_for("Nobody Cam ZZ");
    other.publish(&mut app.session.media.imported_profiles, None, None);
    app.session.lut_profiles.retain(|x| x.id != id);
    app.session.lut_profiles.push(other);
    assert!(!app.session.profile_fits_photo(id, photo));
    frame(&mut app, 2);
    assert!(app.hover_preview.is_none(), "{:?}", app.hover_preview.as_ref().map(|h| h.label.clone()));
    assert!(ctx.data(|m| m.get_temp::<(lightcraft_catalog::PhotoId, String)>(saved)).is_none(), "the saved hover is dropped");
}
