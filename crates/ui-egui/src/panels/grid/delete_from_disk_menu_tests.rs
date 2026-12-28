use std::time::Duration;

use egui::accesskit::Role;
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LightcraftApp, Services};

#[test]
fn local_photos_offer_both_trash_and_permanent_disk_deletion() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("photo.png");
    let image = lightcraft_raster::Rgba8::from_fn(24, 16, |_, _| [30, 90, 150, 255]);
    let options = lightcraft_engine::export::ExportOptions { format: lightcraft_engine::export::ExportFormat::Png, ..Default::default() };
    std::fs::write(&path, lightcraft_engine::export::encode_image(&image, &options).unwrap()).unwrap();
    let app = LightcraftApp::new(lightcraft_engine::Session::new(), Services::default());
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    h.view.ctx.enable_accesskit();
    let timeout = Duration::from_secs(20);
    let request = |h: &mut Headless, method: &str, params: Value| {
        let response = h.request(method, params, timeout);
        assert_eq!(response["ok"], true, "{method}: {response}");
    };
    request(&mut h, "ui.set", json!({"view": "photoGrid"}));
    request(&mut h, "engine.execute", json!({"command": "library.browse", "params": {"path": dir.path(), "subfolders": false}}));
    assert!(h.step_until(timeout, |h| h.app.session.catalog.photos().next().is_some()));
    let photo = h.app.session.catalog.photos().next().unwrap().id;
    let thumb = format!("thumb:{}", photo.0);
    assert!(h.step_until(timeout, |h| crate::control::widget_hit(&h.app, &thumb).is_some()));
    request(&mut h, "ui.clickWidget", json!({"id": thumb, "button": "right"}));

    let menu_row = |h: &Headless| {
        let hit = crate::control::widget_hit(&h.app, "button:contextDeleteFromDisk")?;
        let id = hit.id.accesskit_id();
        h.view.accesskit.as_ref()?.nodes.iter().find_map(|(node_id, node)| {
            (*node_id == id && node.role() == Role::MenuItem && node.label() == Some("Delete from Disk") && !node.is_disabled()).then_some(id)
        })
    };
    assert!(h.step_until(timeout, |h| menu_row(h).is_some()), "the Local photo menu exposes Delete from Disk");
    let disk = menu_row(&h).unwrap();
    assert!(crate::control::widget_hit(&h.app, "button:contextTrashFiles").is_some_and(|hit| hit.enabled), "Move to Trash is still offered");

    request(&mut h, "ui.key", json!({"key": "End"}));
    assert!(h.step_until(timeout, |h| h.view.accesskit.as_ref().is_some_and(|tree| tree.focus == disk)));
    request(&mut h, "ui.key", json!({"key": "Enter"}));
    assert!(h.step_until(timeout, |h| matches!(h.app.ui.dialog, Some(Dialog::ConfirmDeleteFromDisk { .. }))));
    assert!(path.exists(), "the original remains until the user confirms deletion");
}
