//! The canvas tools by keyboard: crop handles, spot removals, gradient handles and mask pins are
//! reached with Tab or focus, moved with the arrow keys (Shift: further), one undo step a press.

use std::time::Duration;

use lightcraft_develop::MaskShape;
use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services, canvas_keys};

const T: Duration = Duration::from_secs(20);

fn detail(panel: &str) -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    // pins on whatever the pointer does: these tests move handles with the keyboard, and a headless
    // pointer is never over the photo, where the Tool Overlay's default Auto shows them
    h.app.ui.tool_overlay = crate::state::ToolOverlay::Always;
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("engine.execute", json!({"command": panel}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    h
}

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) -> serde_json::Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    r["result"].clone()
}

fn develop(h: &Headless) -> lightcraft_develop::DevelopSettings {
    let id = h.app.session.active().expect("active photo");
    (*h.app.session.develop_of(id).unwrap_or_default()).clone()
}

fn focus(h: &mut Headless, key: &str) {
    h.step();
    h.view.ctx.memory_mut(|m| m.request_focus(canvas_keys::id(key)));
    h.step();
    h.step();
    assert_eq!(h.view.ctx.memory(|m| m.focused()), Some(canvas_keys::id(key)), "{key} takes the focus");
}

fn key(h: &mut Headless, name: &str, shift: bool) {
    let r = h.request("ui.key", json!({"key": name, "shift": shift}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
}

fn put_faces(h: &mut Headless, count: usize) {
    let id = h.app.session.active().unwrap();
    let mut meta = h.app.session.catalog.photo(id).unwrap().meta.clone();
    meta.regions = (0..count)
        .map(|i| {
            let x = 0.2 + i as f64 * 0.3;
            lightcraft_meta::Region {
                rect: lightcraft_geom::Rect { x0: x, y0: 0.3, x1: x + 0.2, y1: 0.6 },
                kind: lightcraft_meta::RegionKind::Face,
                name: None,
                description: None,
            }
        })
        .collect();
    h.app.session.commit("setup", lightcraft_catalog::Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
}

fn focus_faces(h: &mut Headless, count: usize) {
    let id = h.app.session.active().unwrap();
    put_faces(h, count);
    exec(h, "view.faceBoxes", json!({"show":true}));
    h.view.ctx.enable_accesskit();
    focus(h, &format!("face:{}:0", id.0));
}

#[test]
fn face_box_tabs_move_resize_and_delete_in_view_coordinates_without_deleting_the_photo() {
    let mut h = detail("panel.edit");
    let id = h.app.session.active().unwrap();
    put_faces(&mut h, 1);
    exec(&mut h, "photo.rotateRight", json!({"ids":[id.0]}));
    exec(&mut h, "view.faceBoxes", json!({"show":true}));
    h.view.ctx.enable_accesskit();
    h.step();
    h.step();
    let handle = canvas_keys::id(&format!("face:{}:0", id.0));
    let focused = |h: &Headless| h.view.ctx.memory(|m| m.focused()) == Some(handle);
    for _ in 0..200 {
        key(&mut h, "tab", false);
        if focused(&h) {
            break;
        }
    }
    assert!(focused(&h), "Tab reaches the face with the pointer away from it");
    let accessible = h.view.accesskit.as_ref().unwrap();
    let node =
        accessible.nodes.iter().map(|(_, n)| n).find(|n| n.label().is_some_and(|s| s.starts_with("Add name") && s.contains("editable"))).unwrap();
    assert_eq!(node.role(), egui::accesskit::Role::Button);
    assert!(node.supports_action(egui::accesskit::Action::Focus));
    let shown = |h: &Headless| {
        let photo = h.app.session.catalog.photo(id).unwrap();
        photo.develop.orientation.map_norm_rect(photo.meta.regions[0].rect)
    };
    let before = shown(&h);
    key(&mut h, "right", false);
    let moved = shown(&h);
    assert!(moved.x0 > before.x0 && moved.x1 > before.x1);
    assert_eq!(moved.y0, before.y0);
    assert!(focused(&h));
    key(&mut h, "down", true);
    let resized = shown(&h);
    assert!(resized.y1 > moved.y1 && resized.y0 == moved.y0);
    assert!(focused(&h));
    key(&mut h, "delete", false);
    let photo = h.app.session.catalog.photo(id).unwrap();
    assert!(photo.meta.regions.is_empty() && !photo.deleted);
    assert_eq!(h.app.session.active(), Some(id));
    for expected in [resized, moved, before] {
        exec(&mut h, "edit.undo", json!({}));
        assert_eq!(shown(&h), expected);
    }
}

#[test]
fn face_box_tab_order_is_independent_of_the_hovered_box() {
    let mut h = detail("panel.edit");
    let id = h.app.session.active().unwrap().0;
    put_faces(&mut h, 2);
    exec(&mut h, "view.faceBoxes", json!({"show":true}));
    h.view.ctx.enable_accesskit();
    h.step();
    let first = format!("face:{id}:0");
    let second = format!("face:{id}:1");
    let center = h.app.widgets.iter().find(|(w, _)| *w == format!("canvasHandle:{first}")).unwrap().1.center();
    h.events.push(egui::Event::PointerMoved(center));
    h.step();
    let handles = [canvas_keys::id(&first), canvas_keys::id(&second)];
    let mut visited = Vec::new();
    for _ in 0..200 {
        key(&mut h, "tab", false);
        if let Some(focused) = h.view.ctx.memory(|m| m.focused()).filter(|id| handles.contains(id)) {
            visited.push(focused);
            if visited.len() == handles.len() {
                break;
            }
        }
    }
    assert_eq!(visited, handles);
}

#[test]
fn an_ignored_face_does_not_intercept_controls_for_an_overlapping_face() {
    let mut h = detail("panel.edit");
    let id = h.app.session.active().unwrap();
    put_faces(&mut h, 2);
    let mut meta = h.app.session.catalog.photo(id).unwrap().meta.clone();
    let suppressed = lightcraft_geom::Rect { x0: 0.4, y0: 0.4, x1: 0.6, y1: 0.6 };
    meta.regions[0].rect = suppressed;
    meta.regions[1].rect = lightcraft_geom::Rect { x0: 0.25, y0: 0.25, x1: 0.75, y1: 0.75 };
    h.app.session.commit("overlapping boxes", lightcraft_catalog::Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    let rows = h.app.session.execute("faces.unnamed", &json!({})).unwrap();
    let face = rows["faces"].as_array().unwrap().iter().find(|f| f["photo"] == id.0 && f["index"] == 0).unwrap();
    exec(&mut h, "faces.ignore", json!({"faces":[face]}));
    let ignored = h.app.session.catalog.photo(id).unwrap().meta.regions[0].clone();
    exec(&mut h, "view.faceBoxes", json!({"show":true}));
    h.step();
    // Both boxes have the same center, so the smaller box would normally win this hover.
    let center = h.app.widgets.iter().find(|(widget, _)| widget == "regionBody:1").unwrap().1.center();
    h.events.push(egui::Event::PointerMoved(center));
    h.step();
    h.step();
    assert!(!h.app.widgets.iter().any(|(widget, _)| widget == "regionBody:0" || widget == "regionRemove:0"));
    let removed = h.request("ui.clickWidget", json!({"id":"regionRemove:1"}), T);
    assert_eq!(removed["ok"], true, "{removed}");
    assert_eq!(h.app.session.catalog.photo(id).unwrap().meta.regions, [ignored], "only the visible region can be removed");
}

#[test]
fn an_external_face_removal_does_not_transfer_delete_to_the_next_face() {
    let mut h = detail("panel.edit");
    h.app.ui.settings.confirm_delete = false;
    let id = h.app.session.active().unwrap();
    focus_faces(&mut h, 2);
    let other = h.app.session.catalog.photo(id).unwrap().meta.regions[1].clone();
    exec(&mut h, "photo.removeRegion", json!({"id":id,"index":0}));
    key(&mut h, "delete", false);
    let photo = h.app.session.catalog.photo(id).unwrap();
    assert_eq!(photo.meta.regions, [other]);
    assert!(!photo.deleted && h.app.ui.dialog.is_none());
}

#[test]
fn a_small_imported_face_can_move_without_shrinking_or_changing_its_size() {
    let mut h = detail("panel.edit");
    let id = h.app.session.active().unwrap();
    put_faces(&mut h, 1);
    let mut meta = h.app.session.catalog.photo(id).unwrap().meta.clone();
    let before = lightcraft_geom::Rect { x0: 0.2, y0: 0.3, x1: 0.203, y1: 0.304 };
    meta.regions[0].rect = before;
    h.app.session.commit("small imported box", lightcraft_catalog::Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    exec(&mut h, "view.faceBoxes", json!({"show":true}));
    focus(&mut h, &format!("face:{}:0", id.0));
    key(&mut h, "right", false);
    let moved = h.app.session.catalog.photo(id).unwrap().meta.regions[0].rect;
    assert!(moved.x0 > before.x0 && (moved.width() - before.width()).abs() < 1e-12);
    assert_eq!((moved.y0, moved.y1), (before.y0, before.y1));
    let smaller = lightcraft_geom::Rect { x1: moved.x0 + moved.width() / 2.0, ..moved };
    assert!(h.app.run("photo.setRegion", json!({"id":id,"index":0,"rect":smaller})).is_err());
    key(&mut h, "right", true);
    let wider = h.app.session.catalog.photo(id).unwrap().meta.regions[0].rect;
    assert!(wider.width() > moved.width());
    assert_eq!((wider.y0, wider.y1), (moved.y0, moved.y1));
}

#[test]
fn removing_the_last_face_by_keyboard_keeps_repeated_delete_off_the_photo() {
    let mut h = detail("panel.edit");
    let id = h.app.session.active().unwrap();
    h.app.ui.settings.confirm_delete = false;
    focus_faces(&mut h, 1);
    for (pressed, repeat) in [(true, false), (true, true), (false, false)] {
        h.events.push(egui::Event::Key { key: egui::Key::Delete, physical_key: None, pressed, repeat, modifiers: egui::Modifiers::NONE });
        h.step();
    }
    key(&mut h, "delete", false);
    let photo = h.app.session.catalog.photo(id).unwrap();
    assert!(photo.meta.regions.is_empty());
    assert!(!photo.deleted, "a held key or another press escaped the face overlay");
    assert_eq!(h.app.session.active(), Some(id));
    assert!(h.app.ui.dialog.is_none());
    let focus = h.view.ctx.memory(|m| m.focused());
    assert!(focus.is_some(), "the overlay keeps focus after the last removal");
    let tree = h.view.accesskit.as_ref().unwrap();
    let (_, node) = tree.nodes.iter().find(|(id, _)| *id == tree.focus).expect("focused overlay in AccessKit");
    assert!(node.label().or_else(|| node.value()).is_some_and(|s| s.starts_with("Face boxes")), "{node:?}");
    key(&mut h, "tab", false);
    assert_ne!(h.view.ctx.memory(|m| m.focused()), focus, "Tab leaves the face overlay");
}

#[test]
fn deleting_a_face_twice_keeps_the_photo_in_its_album_and_the_other_box_intact() {
    let mut h = detail("panel.edit");
    let id = h.app.session.active().unwrap();
    let album = exec(&mut h, "album.create", json!({"name":"Faces","ids":[id]}));
    exec(&mut h, "library.source", json!({"kind":"album","id":album["id"]}));
    focus_faces(&mut h, 2);
    let other = h.app.session.catalog.photo(id).unwrap().meta.regions[1].rect;
    key(&mut h, "delete", false);
    key(&mut h, "delete", false);
    assert_eq!(h.app.session.visible(), &[id]);
    let photo = h.app.session.catalog.photo(id).unwrap();
    assert_eq!(photo.meta.regions.len(), 1);
    assert_eq!(photo.meta.regions[0].rect, other);
    assert!(h.app.ui.dialog.is_none());
}

#[test]
fn naming_a_face_by_mouse_leaves_the_arrows_for_photo_navigation() {
    let mut h = detail("panel.edit");
    let vis = h.app.session.visible_cloned();
    let id = vis[0];
    exec(&mut h, "library.select", json!({"ids":[id.0]}));
    put_faces(&mut h, 1);
    exec(&mut h, "view.faceBoxes", json!({"show":true}));
    h.step();
    let center = h.app.widgets.iter().find(|(w, _)| *w == format!("canvasHandle:face:{}:0", id.0)).unwrap().1.center();
    h.events.push(egui::Event::PointerMoved(center));
    h.step();
    h.step();
    let clicked = h.request("ui.clickWidget", json!({"id":"regionLabel:0"}), T);
    assert_eq!(clicked["ok"], true, "{clicked}");
    h.step();
    h.step();
    assert!(h.app.ui.name_edit.is_some());
    h.events.push(egui::Event::Text("River".into()));
    h.step();
    key(&mut h, "enter", false);
    assert_eq!(h.app.session.catalog.photo(id).unwrap().meta.regions[0].name.as_deref(), Some("River"));
    let face = h.app.session.catalog.photo(id).unwrap().meta.regions[0].clone();
    key(&mut h, "right", false);
    assert_eq!(h.app.session.catalog.photo(id).unwrap().meta.regions[0], face);
    assert_eq!(h.app.session.active(), Some(vis[1]));
}

#[test]
fn a_face_replaced_while_naming_does_not_inherit_the_editor_or_delete() {
    for exit in ["escape", "enter"] {
        let mut h = detail("panel.edit");
        h.app.ui.settings.confirm_delete = false;
        let id = h.app.session.active().unwrap();
        focus_faces(&mut h, 2);
        let other = h.app.session.catalog.photo(id).unwrap().meta.regions[1].clone();
        key(&mut h, "enter", false);
        h.step();
        h.step();
        assert!(h.app.ui.name_edit.is_some());
        h.events.push(egui::Event::Text("River".into()));
        h.step();
        exec(&mut h, "photo.removeRegion", json!({"id":id,"index":0}));
        key(&mut h, exit, false);
        key(&mut h, "delete", false);
        let photo = h.app.session.catalog.photo(id).unwrap();
        assert_eq!(photo.meta.regions, [other]);
        assert!(!photo.deleted && h.app.ui.dialog.is_none());
    }
}

#[test]
fn removing_a_face_leaves_the_arrows_for_the_photo_and_modified_delete_for_shortcuts() {
    let mut h = detail("panel.edit");
    let vis = h.app.session.visible_cloned();
    let id = vis[0];
    exec(&mut h, "library.select", json!({"ids":[id.0]}));
    h.app.ui.settings.keymap.insert("photo.increaseRating".into(), "Shift+Delete".into());
    focus_faces(&mut h, 1);
    let before = h.app.session.catalog.photo(id).unwrap().rating;
    key(&mut h, "delete", true);
    let photo = h.app.session.catalog.photo(id).unwrap();
    assert!(photo.rating > before);
    assert_eq!(photo.meta.regions.len(), 1);
    key(&mut h, "delete", false);
    assert!(h.app.session.catalog.photo(id).unwrap().meta.regions.is_empty());
    key(&mut h, "right", false);
    assert_eq!(h.app.session.active(), Some(vis[1]));
}

#[test]
fn a_shift_change_after_delete_does_not_send_the_press_to_the_photo() {
    for key in [egui::Key::Delete, egui::Key::Backspace] {
        let mut h = detail("panel.edit");
        let id = h.app.session.active().unwrap();
        h.app.ui.settings.confirm_delete = false;
        focus_faces(&mut h, 1);
        let press = egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
        h.events.extend([egui::Event::ModifiersChanged(egui::Modifiers::NONE), press, egui::Event::ModifiersChanged(egui::Modifiers::SHIFT)]);
        h.step();
        let photo = h.app.session.catalog.photo(id).unwrap();
        assert!(!photo.deleted && h.app.ui.dialog.is_none(), "Delete escaped to the photo");
        assert!(photo.meta.regions.is_empty(), "the unmodified press belongs to the box");
    }
}

#[test]
fn face_arrows_use_shift_at_the_press_even_after_a_release_in_the_same_frame() {
    let mut h = detail("panel.edit");
    let id = h.app.session.active().unwrap();
    focus_faces(&mut h, 1);
    let rect = |h: &Headless| h.app.session.catalog.photo(id).unwrap().meta.regions[0].rect;
    let before = rect(&h);
    let press = |modifiers| egui::Event::Key { key: egui::Key::ArrowRight, physical_key: None, pressed: true, repeat: false, modifiers };
    h.events.extend([
        egui::Event::ModifiersChanged(egui::Modifiers::SHIFT),
        press(egui::Modifiers::SHIFT),
        egui::Event::ModifiersChanged(egui::Modifiers::NONE),
    ]);
    h.step();
    let resized = rect(&h);
    assert!(resized.width() > before.width() && resized.x0 == before.x0);
    h.events.extend([press(egui::Modifiers::NONE), egui::Event::ModifiersChanged(egui::Modifiers::SHIFT)]);
    h.step();
    let moved = rect(&h);
    assert!(moved.x0 > resized.x0 && (moved.width() - resized.width()).abs() < 1e-12);
}

#[test]
fn a_repeated_face_arrow_does_not_swallow_undo_in_the_same_frame() {
    let mut h = detail("panel.edit");
    let id = h.app.session.active().unwrap();
    focus_faces(&mut h, 1);
    let original = h.app.session.catalog.photo(id).unwrap().meta.regions.clone();
    let press = |key, modifiers, repeat| egui::Event::Key { key, physical_key: None, pressed: true, repeat, modifiers };
    h.events.push(press(egui::Key::ArrowRight, egui::Modifiers::NONE, false));
    h.step();
    assert_ne!(h.app.session.catalog.photo(id).unwrap().meta.regions, original);
    h.events.extend([
        press(egui::Key::ArrowRight, egui::Modifiers::NONE, true),
        egui::Event::ModifiersChanged(egui::Modifiers::COMMAND),
        press(egui::Key::Z, egui::Modifiers::COMMAND, false),
    ]);
    h.step();
    assert_eq!(h.app.session.catalog.photo(id).unwrap().meta.regions, original);
}

#[test]
fn a_face_name_draft_cannot_revive_when_an_identical_box_takes_its_slot_between_frames() {
    let mut h = detail("panel.edit");
    let id = h.app.session.active().unwrap();
    put_faces(&mut h, 2);
    let mut meta = h.app.session.catalog.photo(id).unwrap().meta.clone();
    let first = meta.regions[0].clone();
    meta.regions.insert(1, first.clone());
    h.app.session.commit("duplicate imported boxes", lightcraft_catalog::Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    exec(&mut h, "view.faceBoxes", json!({"show":true}));
    focus(&mut h, &format!("face:{}:0", id.0));
    key(&mut h, "enter", false);
    h.step();
    h.step();
    h.events.push(egui::Event::Text("River".into()));
    h.step();
    assert_eq!(h.app.ui.name_edit.as_ref().unwrap().text, "River");
    h.app.run("photo.removeRegion", json!({"id":id,"index":0})).unwrap();
    h.app.run("photo.setRegion", json!({"id":id,"index":1,"rect":first.rect})).unwrap();
    key(&mut h, "enter", false);
    assert_eq!(h.app.session.catalog.photo(id).unwrap().meta.regions, [first.clone(), first]);
}

#[test]
fn a_face_moved_away_from_focus_announces_its_new_geometry_once() {
    let mut h = detail("panel.edit");
    let id = h.app.session.active().unwrap();
    focus_faces(&mut h, 2);
    let announcements = |h: &Headless| {
        let tree = h.view.accesskit.as_ref().unwrap();
        tree.nodes
            .iter()
            .filter(|(node_id, node)| {
                *node_id != tree.focus
                    && node.live() == Some(egui::accesskit::Live::Polite)
                    && node.label().is_some_and(|s| s.contains("face box"))
                    && node.value().is_some_and(|s| s.contains("width"))
            })
            .count()
    };
    assert_eq!(announcements(&h), 0);
    let mut rect = h.app.session.catalog.photo(id).unwrap().meta.regions[1].rect;
    rect.x1 += 0.1;
    h.app.run("photo.setRegion", json!({"id":id,"index":1,"rect":rect})).unwrap();
    h.step();
    assert_eq!(announcements(&h), 1);
    h.step();
    assert_eq!(announcements(&h), 0);
    assert!(h.view.ctx.memory(|m| m.has_focus(canvas_keys::id(&format!("face:{}:0", id.0)))));
}

#[test]
fn a_repeated_face_delete_does_not_swallow_undo_in_the_same_frame() {
    let mut h = detail("panel.edit");
    let id = h.app.session.active().unwrap();
    h.app.ui.settings.confirm_delete = false;
    focus_faces(&mut h, 1);
    let original = h.app.session.catalog.photo(id).unwrap().meta.regions.clone();
    let press = |key, modifiers, repeat| egui::Event::Key { key, physical_key: None, pressed: true, repeat, modifiers };
    h.events.push(press(egui::Key::Delete, egui::Modifiers::NONE, false));
    h.step();
    assert!(h.app.session.catalog.photo(id).unwrap().meta.regions.is_empty());
    h.events.extend([
        press(egui::Key::Delete, egui::Modifiers::NONE, true),
        egui::Event::ModifiersChanged(egui::Modifiers::COMMAND),
        press(egui::Key::Z, egui::Modifiers::COMMAND, false),
    ]);
    h.step();
    let photo = h.app.session.catalog.photo(id).unwrap();
    assert!(!photo.deleted && h.app.ui.dialog.is_none());
    assert_eq!(photo.meta.regions, original);
}

#[test]
fn a_focused_box_outside_the_zoomed_view_never_deletes_the_photo() {
    let mut h = detail("panel.edit");
    let id = h.app.session.active().unwrap();
    h.app.ui.settings.confirm_delete = false;
    focus_faces(&mut h, 1);
    h.app.run("view.navigate", json!({"zoom":{"percent":400.0}})).unwrap();
    for _ in 0..4 {
        h.step();
    }
    let handle = format!("canvasHandle:face:{}:0", id.0);
    assert!(!h.app.widgets.iter().any(|(key, _)| key == &handle), "the box is off screen");
    key(&mut h, "delete", false);
    let photo = h.app.session.catalog.photo(id).unwrap();
    assert!(!photo.deleted && h.app.ui.dialog.is_none());
    assert_eq!(photo.meta.regions.len(), 1, "an invisible box is not a deletion target");
}

#[test]
fn removing_a_later_box_keeps_the_unchanged_faces_name_draft() {
    let mut h = detail("panel.edit");
    let id = h.app.session.active().unwrap();
    focus_faces(&mut h, 2);
    key(&mut h, "enter", false);
    h.step();
    h.step();
    h.events.push(egui::Event::Text("River".into()));
    h.step();
    exec(&mut h, "photo.removeRegion", json!({"id":id,"index":1}));
    key(&mut h, "enter", false);
    let face = &h.app.session.catalog.photo(id).unwrap().meta.regions[0];
    assert_eq!(face.name.as_deref(), Some("River"));
}

#[test]
fn a_pointer_drag_does_not_move_a_replacement_face() {
    let mut h = detail("panel.edit");
    let id = h.app.session.active().unwrap();
    put_faces(&mut h, 2);
    exec(&mut h, "view.faceBoxes", json!({"show":true}));
    let other = h.app.session.catalog.photo(id).unwrap().meta.regions[1].clone();
    drag_first_face(&mut h, |app| {
        app.run("photo.removeRegion", json!({"id":id,"index":0})).unwrap();
    });
    assert_eq!(h.app.session.catalog.photo(id).unwrap().meta.regions, [other]);
}

#[test]
fn a_pointer_drag_cannot_move_an_identical_face_restored_by_undo() {
    let mut h = detail("panel.edit");
    let id = h.app.session.active().unwrap();
    put_faces(&mut h, 2);
    let mut meta = h.app.session.catalog.photo(id).unwrap().meta.clone();
    meta.regions[0].rect.x1 = meta.regions[0].rect.x0 + 0.003;
    meta.regions[1] = meta.regions[0].clone();
    let original = meta.regions.clone();
    h.app.session.commit("duplicate imported boxes", lightcraft_catalog::Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    exec(&mut h, "photo.removeRegion", json!({"id":id,"index":0}));
    exec(&mut h, "view.faceBoxes", json!({"show":true}));
    drag_first_face(&mut h, |app| {
        app.run("edit.undo", json!({})).unwrap();
    });
    assert_eq!(h.app.session.catalog.photo(id).unwrap().meta.regions, original);
}

fn drag_first_face(h: &mut Headless, during_drag: impl FnOnce(&mut LightcraftApp)) {
    let id = h.app.session.active().unwrap();
    let start = h.app.widgets.iter().find(|(k, _)| *k == format!("canvasHandle:face:{}:0", id.0)).unwrap().1.center();
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    h.events.push(egui::Event::PointerMoved(start));
    h.step();
    h.step();
    h.events.push(button(start, true));
    h.step();
    for dx in [15.0, 30.0] {
        h.events.push(egui::Event::PointerMoved(start + egui::vec2(dx, 0.0)));
        h.step();
    }
    during_drag(&mut h.app);
    let end = start + egui::vec2(50.0, 0.0);
    h.events.push(egui::Event::PointerMoved(end));
    h.step();
    h.events.push(button(end, false));
    h.step();
    h.step();
}

#[test]
fn a_rotated_face_can_shrink_to_the_minimum_and_keep_focus() {
    let mut h = detail("panel.edit");
    let id = h.app.session.active().unwrap();
    put_faces(&mut h, 1);
    exec(&mut h, "photo.setRegion", json!({"id":id,"index":0,"rect":{"x0":0.2,"x1":0.4,"y0":0.3,"y1":0.31}}));
    exec(&mut h, "photo.rotateRight", json!({"ids":[id.0]}));
    exec(&mut h, "view.faceBoxes", json!({"show":true}));
    let handle = format!("face:{}:0", id.0);
    focus(&mut h, &handle);
    let rect = |h: &Headless| h.app.session.catalog.photo(id).unwrap().meta.regions[0].rect;
    let original = rect(&h);
    key(&mut h, "left", true);
    let smaller = rect(&h);
    assert!(smaller.height() < original.height());
    key(&mut h, "left", true);
    assert_eq!(rect(&h), smaller, "further shrinking stops at the limit");
    assert_eq!(h.view.ctx.memory(|m| m.focused()), Some(canvas_keys::id(&handle)));
}

#[test]
fn accepting_a_face_name_returns_delete_to_that_box() {
    let mut h = detail("panel.edit");
    let id = h.app.session.active().unwrap();
    focus_faces(&mut h, 1);
    key(&mut h, "enter", false);
    h.step();
    h.step();
    h.events.push(egui::Event::Text("River".into()));
    h.step();
    key(&mut h, "enter", false);
    assert_eq!(h.app.session.catalog.photo(id).unwrap().meta.regions[0].name.as_deref(), Some("River"));
    let face = canvas_keys::id(&format!("face:{}:0", id.0));
    assert_eq!(h.view.ctx.memory(|m| m.focused()), Some(face), "return from a name to its box");
    key(&mut h, "delete", false);
    assert!(h.app.ui.dialog.is_none(), "Delete reached the photo after naming a face");
    assert!(h.app.session.catalog.photo(id).unwrap().meta.regions.is_empty());
}

#[test]
fn cancelling_a_face_name_returns_backspace_to_the_same_face() {
    let mut h = detail("panel.edit");
    let id = h.app.session.active().unwrap();
    focus_faces(&mut h, 1);
    key(&mut h, "enter", false);
    h.step();
    h.step();
    assert!(h.app.ui.name_edit.is_some());
    key(&mut h, "escape", false);
    assert!(h.app.ui.name_edit.is_none());
    h.step();
    assert_eq!(h.view.ctx.memory(|m| m.focused()), Some(canvas_keys::id(&format!("face:{}:0", id.0))));
    key(&mut h, "backspace", false);
    assert!(h.app.ui.dialog.is_none());
    assert!(h.app.session.catalog.photo(id).unwrap().meta.regions.is_empty());
}

#[test]
fn crop_corner_moves_with_the_arrows_and_shift_moves_further() {
    let mut h = detail("panel.crop");
    let photo = h.app.session.active();
    let r0 = develop(&h).crop.geometry.rect;
    focus(&mut h, "crop:2");
    key(&mut h, "left", false);
    let r1 = develop(&h).crop.geometry.rect;
    assert!(r1.x1 < r0.x1 - 0.001 && (r1.x0 - r0.x0).abs() < 1e-9, "{r0:?} -> {r1:?}");
    // crop:2 is the bottom-right corner: the plain press and Shift+Up act on the same handle
    assert_eq!(h.view.ctx.memory(|m| m.focused()), Some(canvas_keys::id("crop:2")), "the corner keeps the focus");
    key(&mut h, "up", true);
    let r2 = develop(&h).crop.geometry.rect;
    // (the default crop keeps its aspect ratio, so the corner moves the right edge along with the bottom one)
    assert!(r1.y1 - r2.y1 > 5.0 * (r0.y1 - r1.y1), "Shift moves further than a plain press: {r0:?} -> {r1:?} -> {r2:?}");
    assert!((r2.x0 - r1.x0).abs() < 1e-9 && (r2.y0 - r1.y0).abs() < 1e-9, "the opposite corner stays: {r1:?} -> {r2:?}");
    assert_eq!(h.view.ctx.memory(|m| m.focused()), Some(canvas_keys::id("crop:2")), "the corner keeps the focus");
    // the arrows moved the handle, not to another photo
    assert_eq!(h.app.session.active(), photo);
    // one undo step a press
    exec(&mut h, "edit.undo", json!({}));
    assert!((develop(&h).crop.geometry.rect.y1 - r1.y1).abs() < 1e-9);
    // the whole box moves with the box's handle
    focus(&mut h, "crop:8");
    let before = develop(&h).crop.geometry.rect;
    key(&mut h, "right", false);
    let after = develop(&h).crop.geometry.rect;
    assert!((after.x1 - after.x0 - (before.x1 - before.x0)).abs() < 1e-6, "{before:?} -> {after:?}");
}

/// #5693: a plain arrow moves the handle and leaves the focus on it, press after press (egui otherwise
/// takes an unshifted arrow as a move to the nearest widget), and never changes the photo.
#[test]
fn plain_arrows_keep_the_focus_on_every_kind_of_handle() {
    let mut h = detail("panel.crop");
    let photo = h.app.session.active();
    let snapshot = |h: &Headless| format!("{:?}", develop(h));
    // a crop corner, then (with room to move) the box
    focus(&mut h, "crop:0");
    key(&mut h, "right", true);
    key(&mut h, "down", true);
    let mut cases: Vec<(String, &str)> = vec![("crop:2".into(), "left"), ("crop:8".into(), "left"), ("crop:8".into(), "down")];
    let run = |h: &mut Headless, stand_in: &str, k: &str| {
        focus(h, stand_in);
        for n in 1..=2 {
            let before = snapshot(h);
            key(h, k, false);
            assert_ne!(snapshot(h), before, "{stand_in} {k} press {n} moves it");
            assert_eq!(h.view.ctx.memory(|m| m.focused()), Some(canvas_keys::id(stand_in)), "{stand_in} keeps the focus after {k} press {n}");
            assert_eq!(h.app.session.active(), photo, "{k} stays on the photo");
        }
    };
    for (s, k) in cases.drain(..) {
        run(&mut h, &s, k);
    }
    // a spot's target
    exec(&mut h, "panel.remove", json!({}));
    h.step();
    focus(&mut h, "spot:new");
    key(&mut h, "enter", false);
    for k in ["left", "right", "up", "down"] {
        run(&mut h, "spot:0:target", k);
    }
    // a gradient's end and a mask pin
    exec(&mut h, "panel.masking", json!({}));
    exec(&mut h, "mask.add", json!({"kind": "linear", "start": [0.5, 0.2], "end": [0.5, 0.7]}));
    h.step();
    let mid = h.app.session.active_mask.expect("a selected mask");
    let r = h.request("ui.set", json!({"maskPins": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    for k in ["left", "right", "up", "down"] {
        run(&mut h, &format!("mask:{mid}:0:2"), k);
        run(&mut h, &format!("mask:{mid}:0:0"), k);
    }
}

#[test]
fn tab_reaches_the_crop_handles() {
    let mut h = detail("panel.crop");
    let handles: Vec<egui::Id> = (0..9).map(|i| canvas_keys::id(&format!("crop:{i}"))).collect();
    let mut reached = false;
    for _ in 0..200 {
        key(&mut h, "tab", false);
        if h.view.ctx.memory(|m| m.focused()).is_some_and(|f| handles.contains(&f)) {
            reached = true;
            break;
        }
    }
    assert!(reached, "Tab reaches a crop handle");
}

#[test]
fn spots_are_added_and_moved_by_keyboard() {
    let mut h = detail("panel.remove");
    assert!(develop(&h).spots.is_empty());
    focus(&mut h, "spot:new");
    key(&mut h, "right", true);
    key(&mut h, "enter", false);
    let spots = develop(&h).spots;
    assert_eq!(spots.len(), 1, "Return adds a spot");
    let p = spots[0].points[0];
    assert!((p.x - 0.55).abs() < 1e-6 && (p.y - 0.5).abs() < 1e-6, "{p:?}");
    focus(&mut h, "spot:0:target");
    key(&mut h, "down", false);
    let q = develop(&h).spots[0].points[0];
    assert!((q.y - p.y - canvas_keys::STEP).abs() < 1e-6, "{p:?} -> {q:?}");
    if develop(&h).spots[0].source_offset.is_some() {
        let o = develop(&h).spots[0].source_offset;
        focus(&mut h, "spot:0:source");
        key(&mut h, "left", false);
        assert_ne!(develop(&h).spots[0].source_offset, o, "the source moves");
    }
}

/// With no brush chosen (Remove ▸ Mode ▸ None) the keyboard placement point for a new spot is
/// not offered, and Return adds no spot, as a click on the photo adds none.
#[test]
fn return_adds_no_spot_without_a_brush() {
    let mut h = detail("panel.remove");
    h.app.ui.tool.clear();
    h.step();
    assert!(!h.app.widgets.iter().any(|(id, _)| id == "canvasHandle:spot:new"), "no New spot stop to announce");
    h.view.ctx.memory_mut(|m| m.request_focus(canvas_keys::id("spot:new")));
    h.step();
    key(&mut h, "enter", false);
    assert!(develop(&h).spots.is_empty(), "None paints nothing");
}

#[test]
fn gradient_handles_and_pins_move_by_keyboard() {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "linear", "start": [0.5, 0.2], "end": [0.5, 0.7]}));
    h.step();
    let mid = h.app.session.active_mask.expect("a selected mask");
    focus(&mut h, &format!("mask:{mid}:0:2"));
    key(&mut h, "down", false);
    let MaskShape::Linear { start, end } = develop(&h).masks[0].components[0].shape.clone() else { panic!("linear") };
    assert!((end.y - 0.7 - canvas_keys::STEP).abs() < 1e-3 && (start.y - 0.2).abs() < 1e-6, "{start:?} {end:?}");
    // the pin moves the whole gradient
    let r = h.request("ui.set", json!({"maskPins": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    focus(&mut h, &format!("mask:{mid}:0:0"));
    key(&mut h, "right", true);
    let MaskShape::Linear { start: s2, end: e2 } = develop(&h).masks[0].components[0].shape.clone() else { panic!("linear") };
    assert!((s2.x - start.x - canvas_keys::BIG_STEP).abs() < 1e-3 && (e2.x - end.x - canvas_keys::BIG_STEP).abs() < 1e-3);
    // a radial gradient: its right edge widens it
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5], "rx": 0.2, "ry": 0.1}));
    h.step();
    let rid = h.app.session.active_mask.expect("the radial mask");
    let rx = |h: &Headless| match develop(h).masks.iter().find(|m| m.id == rid).map(|m| m.components[0].shape.clone()) {
        Some(MaskShape::Radial { rx, .. }) => rx,
        other => panic!("{other:?}"),
    };
    let rx0 = rx(&h);
    focus(&mut h, &format!("mask:{rid}:0:1"));
    key(&mut h, "right", true);
    assert!(rx(&h) > rx0, "{rx0} -> {}", rx(&h));
}

/// The shape `mask.add` gives a new `kind` mask on a fresh photo.
fn placed_by_mask_add(kind: &str) -> MaskShape {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": kind}));
    develop(&h).masks[0].components[0].shape.clone()
}

/// #2311: a pointer draws a picked gradient by dragging, but by keyboard it is placed at once where `mask.add` puts
/// one: Space on the Create New Mask tile, or Return on the canvas stand-in once L / R picked the tool.
#[test]
fn gradients_are_placed_by_keyboard() {
    let mut h = detail("panel.masking");
    // (the tile is a framework control: the framework's focus stop says where the keyboard is)
    let tile = egui::Id::unique("maskNew:linear");
    let on_tile = |h: &Headless| craft::ui::runtime::focus::focused_rec(&h.view.ctx).is_some_and(|rec| rec.stop.id == tile);
    for _ in 0..300 {
        if on_tile(&h) {
            break;
        }
        key(&mut h, "tab", false);
    }
    assert!(on_tile(&h), "Tab reaches the Linear tile");
    key(&mut h, "space", false);
    let d = develop(&h);
    assert_eq!(d.masks.len(), 1, "Space on the tile places the gradient");
    assert_eq!(d.masks[0].components[0].shape, placed_by_mask_add("linear"), "where mask.add puts it");
    assert!(h.app.ui.tool.is_empty(), "no tool left waiting for a drag");
    // Radial Gradient armed for drawing (`draw`, as a pointer pick in the panel does) places nothing; Return on its
    // stand-in places the ellipse
    exec(&mut h, "tool.radial", json!({"draw": true}));
    h.step();
    assert_eq!((h.app.ui.tool.as_str(), develop(&h).masks.len()), ("draw:radial", 1));
    focus(&mut h, "mask:new");
    key(&mut h, "enter", false);
    let d = develop(&h);
    assert_eq!(d.masks.len(), 2, "Return places it");
    assert_eq!(d.masks[1].components[0].shape, placed_by_mask_add("radial"), "where mask.add puts it");
    assert!(h.app.ui.tool.is_empty());
    // Return on the + menu's Linear Gradient row places a component at once, and puts down a gradient picked before
    exec(&mut h, "tool.linear", json!({"draw": true}));
    h.step();
    assert!(h.app.session.active_mask.is_some(), "a selected mask");
    let r = h.request("ui.clickWidget", json!({"id": "button:maskAddComp"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    let row = crate::control::widget_hit(&h.app, "maskComp:add:linear").expect("the menu's Linear Gradient row").id;
    assert!(craft::ui::runtime::focus::request(&h.view.ctx, craft::ui::runtime::focus::FocusTarget::Id(row)), "the row is a focus stop");
    h.step();
    let before = develop(&h).masks[1].components.len();
    key(&mut h, "enter", false);
    h.step();
    assert!(develop(&h).masks[1].components.len() > before, "Return on the row places a component");
    assert!(h.app.ui.tool.is_empty(), "no gradient left waiting for a drag: {}", h.app.ui.tool);
}

/// While a gradient is picked for drawing, the arrows don't move a handle of the selected mask that had the focus:
/// the drawn gradient, not the old one, is what the next input makes. The handle keeps the focus meanwhile, so the
/// arrows don't go on to the app's shortcuts either (to another photo, with the gradient still picked).
#[test]
fn a_picked_gradient_keeps_the_arrows_off_other_handles() {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "linear", "start": [0.5, 0.2], "end": [0.5, 0.7]}));
    h.step();
    let mid = h.app.session.active_mask.expect("a selected mask");
    let stand_in = format!("mask:{mid}:0:2");
    focus(&mut h, &stand_in);
    let photo = h.app.session.active().expect("active photo");
    let shape = |h: &Headless| h.app.session.develop_of(photo).map(|d| d.masks[0].components[0].shape.clone());
    let focused = |h: &Headless| h.view.ctx.memory(|m| m.focused()) == Some(canvas_keys::id(&stand_in));
    let before = shape(&h);
    exec(&mut h, "tool.radial", json!({"draw": true}));
    h.step();
    // (⇧: egui's own focus moves leave a shifted arrow alone, so the focus stays where the handle keeps it)
    for k in ["down", "right"] {
        key(&mut h, k, true);
        assert!(focused(&h), "the handle keeps the focus after ⇧{k}");
        assert_eq!(h.app.session.active(), Some(photo), "⇧{k} stays on the photo");
    }
    for k in ["down", "right"] {
        key(&mut h, k, false);
        assert_eq!(h.app.session.active(), Some(photo), "{k} stays on the photo");
    }
    assert_eq!(shape(&h), before, "the handle stayed");
    assert_eq!(h.app.ui.tool, "draw:radial", "the gradient is still picked");
    key(&mut h, "esc", false);
    assert!(h.app.ui.tool.is_empty(), "Esc puts it down: {}", h.app.ui.tool);
}

/// Arrow presses that move a gradient's end off the pane keep it the focused control: it is no
/// longer drawn or grabbable there, but its stand-in stays, under the same name, kept on the pane,
/// and the arrows bring it back.
#[test]
fn a_mask_handle_moved_off_the_pane_keeps_the_focus() {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "linear", "start": [0.5, 0.2], "end": [0.5, 0.8]}));
    h.step();
    let mid = h.app.session.active_mask.expect("a selected mask");
    let stand_in = format!("mask:{mid}:0:2");
    // (the end's pointer grip, registered while it is drawn on the pane)
    let grip = format!("maskHandle:{mid}:0:1");
    let has = |h: &Headless, id: &str| h.app.widgets.iter().any(|(w, _)| w == id);
    let end_y = |h: &Headless| match develop(h).masks[0].components[0].shape.clone() {
        MaskShape::Linear { end, .. } => end.y,
        other => panic!("{other:?}"),
    };
    let focused = |h: &Headless| h.view.ctx.memory(|m| m.focused()) == Some(canvas_keys::id(&stand_in));
    focus(&mut h, &stand_in);
    assert!(has(&h, &grip), "the end starts on the pane");
    let mut presses = 0;
    while has(&h, &grip) {
        key(&mut h, "down", true);
        presses += 1;
        assert!(presses < 60, "the end leaves the pane: y {}", end_y(&h));
        assert!(focused(&h), "the end keeps the focus at y {}", end_y(&h));
    }
    // a little further, then frames without a key
    key(&mut h, "down", true);
    h.step();
    h.step();
    assert!(focused(&h), "off the pane, the end keeps the focus");
    assert!(!has(&h, &grip), "off the pane, the end is not grabbable");
    let canvas = h.app.canvas_rect.expect("the canvas");
    let rect = h.app.widgets.iter().find(|(w, _)| w == &format!("canvasHandle:{stand_in}")).map(|(_, r)| *r).expect("the end's stand-in stays");
    assert!(canvas.expand(1.0).contains(rect.center()), "kept on the pane: {rect:?} in {canvas:?}");
    let off = end_y(&h);
    // the arrows still move it, and bring it back onto the pane, still focused
    key(&mut h, "up", true);
    assert!(end_y(&h) < off, "{off} -> {}", end_y(&h));
    assert!(focused(&h), "the end keeps the focus at y {}", end_y(&h));
    let mut presses = 0;
    while !has(&h, &grip) {
        key(&mut h, "up", true);
        presses += 1;
        assert!(presses < 60, "the end comes back: y {}", end_y(&h));
        assert!(focused(&h), "the end keeps the focus at y {}", end_y(&h));
    }
}
